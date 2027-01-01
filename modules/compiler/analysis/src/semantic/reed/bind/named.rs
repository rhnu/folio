//! Typed forms, flags and membership lower to resolved calls. No synthetic
//! SDK identifier should replace the user's symbol at the same source location.
use folio_hir::{Argument, CallTarget, Dispatch, NameRef, StmtId};

use super::{
    Binder, Binding, E, Entry, ExprId, Op, ParameterDefault, SourceSpan, Symbol, Type, assignable,
    ast, constants, control::Condition, display, nullable, places::Access,
};

impl Binder<'_> {
    pub(super) fn variant(
        &mut self,
        receiver: &ast::Expr,
        name: &ast::Name,
        at: SourceSpan,
        access: Access,
    ) -> Option<ExprId> {
        let root = constants::qualifier_root(receiver)?;
        if self.locals.contains_key(&root.text) {
            return None;
        }
        let entry = constants::enumeration(self.world, self.scope, &mut self.facts, receiver)?;
        let Some(variant) = self.world.variants(&entry.info.ty)?.get(&name.text) else {
            return Some(self.error(
                self.at(name.range),
                "reed.unknown-variant",
                format!("no member {}.{}", display(&entry.info.ty), name.text),
            ));
        };
        Some(self.value(variant, None, name, at, access))
    }

    pub(super) fn read_form(
        &mut self,
        owner: &str,
        name: &str,
        ty: &Type,
        at: SourceSpan,
    ) -> ExprId {
        let source = &self.world.reed.units[owner].names.forms[name];
        let form = nullable(Type::Script("Form".into()));
        let Some(api) =
            self.world
                .sdk_function("Game", "GetFormFromFile", &[Type::Int, Type::String], &form)
        else {
            // The declaration already has a diagnostic for the missing API.
            return self.missing(at);
        };
        // These operands have no spelling at the use site. Leave its type
        // and member completion to the actual Form expression.
        let mut synthetic = at;
        synthetic.range.end = synthetic.range.start;
        let id = self.literal(synthetic, source.id.clone());
        let plugin = self.literal(synthetic, source.plugin.clone());
        let value = self.sdk_call(
            api,
            None,
            [id, plugin],
            if *ty == form { at } else { synthetic },
        );
        if *ty == form {
            return value;
        }
        self.push(
            at,
            ty.clone(),
            E::Cast {
                value,
                target: ty.clone(),
            },
            None,
        )
    }

    pub(super) fn set_operation(
        &mut self,
        lhs: ExprId,
        op: &str,
        site: SourceSpan,
        rhs: ExprId,
        at: SourceSpan,
    ) -> ExprId {
        if self.exits(lhs) {
            return lhs;
        }
        if self.exits(rhs) {
            let first = self.nodes.push_stmt(super::Statement::Expression(lhs));
            return self.push(
                at,
                Type::Never,
                E::Block {
                    statements: vec![first],
                    tail: Some(rhs),
                },
                None,
            );
        }
        let ty = self.ty(lhs);
        let other = self.ty(rhs);
        if matches!(ty, Type::Error) || matches!(other, Type::Error) {
            return self.missing(at);
        }
        let membership = matches!(op, "in" | "!in");
        if membership && !matches!(other, Type::Enum { flags: true, .. }) {
            return self.membership(lhs, rhs, &other, op == "!in", site, at);
        }
        if ty != other || !matches!(ty, Type::Enum { flags: true, .. }) {
            return self.error(
                site,
                "reed.flag-type",
                format!(
                    "operator {op} needs two values of the same flags type, found {} and {}",
                    display(&ty),
                    display(&other)
                ),
            );
        }
        if let (E::Literal(a), E::Literal(b)) = (&self.nodes[lhs].kind, &self.nodes[rhs].kind)
            && let Some(value) = constants::combine_flags(a, op, b)
        {
            let result = if membership { Type::Bool } else { ty };
            return self.push(at, result, E::Literal(value), None);
        }
        if !self.world.reed.skse {
            return self.error(
                site,
                "reed.skse-disabled",
                "runtime flags operations require skse = true under [languages.reed]",
            );
        }
        let method = if op == "|" { "LogicalOr" } else { "LogicalAnd" };
        let Some(api) =
            self.world
                .sdk_function("Math", method, &[Type::Int, Type::Int], &Type::Int)
        else {
            return self.error(
                site,
                "reed.flag-api",
                format!("runtime {op} requires Math.{method}(Int, Int) returning Int from SKSE"),
            );
        };
        self.coerce(lhs, &Type::Int);
        self.coerce(rhs, &Type::Int);
        if membership {
            let (store, bits) = self.needle(lhs);
            let common = self.sdk_call(api, None, [bits, rhs], site);
            let test = self.push(
                at,
                Type::Bool,
                E::Binary {
                    operator: if op == "in" { Op::Equal } else { Op::NotEqual }.at(site),
                    left: common,
                    right: bits,
                },
                None,
            );
            return self.finish_membership(store, test);
        }
        let value = self.sdk_call(api, None, [lhs, rhs], site);
        self.push(at, ty.clone(), E::Cast { value, target: ty }, None)
    }

    // A method evaluates its receiver first, but in 'item in collection' the
    // item comes first. Flags and range tests also read that operand twice.
    fn needle(&mut self, value: ExprId) -> (Option<StmtId>, ExprId) {
        if matches!(self.nodes[value].kind, E::Literal(_)) {
            return (None, value);
        }
        if self.ty(value) == Type::None {
            let stmt = self.nodes.push_stmt(super::Statement::Expression(value));
            return (
                Some(stmt),
                self.literal(self.nodes[value].span, "none".into()),
            );
        }
        let (stmt, saved) = self.save(value, "item");
        (Some(stmt), saved)
    }

    fn finish_membership(&mut self, store: Option<StmtId>, test: ExprId) -> ExprId {
        store.map_or(test, |stmt| self.saved_test(stmt, test))
    }

    /// The lower bound is required, but the upper bound runs only if the
    /// item reaches the lower bound. Its writes are certain only on a hit.
    pub(super) fn range_membership(
        &mut self,
        item: &ast::Expr,
        start: &ast::Expr,
        end: &ast::Expr,
        inclusive: bool,
        negated: bool,
        at: SourceSpan,
    ) -> Condition {
        let item = self.expr(item);
        self.coerce(item, &Type::Int);
        let start = self.expr(start);
        self.coerce(start, &Type::Int);
        let skipped = self.flow.clone();
        let end = self.expr(end);
        self.coerce(end, &Type::Int);
        if self.exits(end) {
            self.flow = skipped.clone();
        }
        let hit = self.flow.clone();
        let mut miss = skipped;
        miss.intersect(&hit);
        if self.exits(item) || self.exits(start) {
            return Condition {
                value: self.bool_binary(at, Op::GreaterEqual, item, start),
                yes: hit,
                no: miss,
            };
        }
        let (store, item) = self.needle(item);
        let (low, high, join, yes, no) = if negated {
            (
                Op::Less,
                if inclusive {
                    Op::Greater
                } else {
                    Op::GreaterEqual
                },
                Op::Or,
                miss,
                hit,
            )
        } else {
            (
                Op::GreaterEqual,
                if inclusive { Op::LessEqual } else { Op::Less },
                Op::And,
                hit,
                miss,
            )
        };
        let lower = self.bool_binary(self.nodes[start].span, low, item, start);
        let upper = self.bool_binary(self.nodes[end].span, high, item, end);
        let test = self.bool_binary(at, join, lower, upper);
        Condition {
            value: self.finish_membership(store, test),
            yes,
            no,
        }
    }

    fn membership(
        &mut self,
        lhs: ExprId,
        rhs: ExprId,
        collection: &Type,
        negated: bool,
        site: SourceSpan,
        at: SourceSpan,
    ) -> ExprId {
        if matches!(collection, Type::Nullable(_)) {
            return self.error(
                self.nodes[rhs].span,
                "reed.nullable-receiver",
                "check the collection for none before using in",
            );
        }
        if let Some(find) =
            crate::intrinsic_signature("Find", Some((collection, crate::SourceLanguage::Reed)))
        {
            self.coerce(lhs, &find.parameters[0].1);
            let (store, item) = self.needle(lhs);
            let ParameterDefault::Literal(start) = &find.parameters[1].2 else {
                unreachable!("array Find has a literal start index");
            };
            let index = self.literal(site, start.clone());
            let symbol = Symbol::Intrinsic {
                name: find.name.clone(),
            };
            let target = CallTarget {
                name: find.name,
                dispatch: Dispatch::ArrayFind {
                    array: rhs,
                    reverse: false,
                },
                parameters: find.parameters.into_iter().map(|(_, ty, _)| ty).collect(),
            };
            let found = self.generated_call(target, find.result, symbol, None, [item, index], site);
            let zero = self.literal(site, "0".into());
            let test = self.push(
                at,
                Type::Bool,
                E::Binary {
                    operator: if negated { Op::Less } else { Op::GreaterEqual }.at(site),
                    left: found,
                    right: zero,
                },
                None,
            );
            return self.finish_membership(store, test);
        }
        if !assignable(self.world, collection, &Type::Script("FormList".into())) {
            return self.error(
                site,
                "reed.membership-type",
                format!(
                    "membership requires an array, FormList, flags value or integer range, found {}",
                    display(collection)
                ),
            );
        }
        let form = nullable(Type::Script("Form".into()));
        let Some(api) = self.world.sdk_member(
            "FormList",
            "HasForm",
            std::slice::from_ref(&form),
            &Type::Bool,
            false,
        ) else {
            return self.error(
                site,
                "reed.form-list-api",
                "in requires the instance method FormList.HasForm(Form?) returning Bool",
            );
        };
        self.coerce(lhs, &api.info.parameters[0].1);
        let (store, item) = self.needle(lhs);
        let test = self.sdk_call(api, Some(rhs), [item], at);
        let test = if negated {
            self.push(
                at,
                Type::Bool,
                E::Unary {
                    operator: folio_hir::UnaryOperator::Not,
                    operand: test,
                },
                None,
            )
        } else {
            test
        };
        self.finish_membership(store, test)
    }

    fn sdk_call<const N: usize>(
        &mut self,
        api: Entry,
        receiver: Option<ExprId>,
        args: [ExprId; N],
        at: SourceSpan,
    ) -> ExprId {
        let dispatch = if receiver.is_some() {
            Dispatch::Method { receiver }
        } else {
            Dispatch::Global {
                script: api.owner().into(),
            }
        };
        let target = CallTarget {
            dispatch,
            name: api.info.name,
            parameters: api
                .info
                .parameters
                .into_iter()
                .map(|(_, ty, _)| ty)
                .collect(),
        };
        self.generated_call(
            target,
            api.info.ty,
            api.symbol,
            api.info.definition,
            args,
            at,
        )
    }

    fn generated_call<const N: usize>(
        &mut self,
        target: CallTarget,
        result: Type,
        symbol: Symbol,
        definition: Option<SourceSpan>,
        args: [ExprId; N],
        at: SourceSpan,
    ) -> ExprId {
        let mut origin = at;
        origin.range.end = origin.range.start;
        let name = NameRef {
            text: target.name.clone(),
            span: origin,
        };
        let callee = self.push(
            origin,
            result.clone(),
            E::Reference(name.clone()),
            Some(Binding {
                symbol,
                name,
                definition,
            }),
        );
        let arguments = args
            .into_iter()
            .enumerate()
            .map(|(index, value)| Argument {
                value,
                label: None,
                parameter: Some(index),
            })
            .collect();
        self.push(
            at,
            result,
            E::Call {
                callee,
                target: Some(target),
                arguments,
                parameter_defaults: vec![None; args.len()],
            },
            None,
        )
    }
}
