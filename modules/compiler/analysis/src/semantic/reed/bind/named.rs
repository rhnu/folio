//! Typed forms and dynamic flags lower to resolved global calls. No synthetic
//! SDK identifier should replace the user's symbol at the same source location.
use folio_hir::{Argument, CallTarget, Dispatch, NameRef};

use super::{
    Binder, Binding, E, Entry, ExprId, SourceSpan, Type, ast, constants, display, nullable,
    places::Access,
};

impl Binder<'_> {
    pub(super) fn variant(
        &mut self,
        receiver: &ast::Expr,
        name: &ast::Name,
        at: SourceSpan,
        access: Access,
    ) -> Option<ExprId> {
        let root = match &receiver.kind {
            ast::ExprKind::Member { receiver, .. } => receiver.as_ref(),
            _ => receiver,
        };
        let ast::ExprKind::Name(root) = &root.kind else {
            return None;
        };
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
        let value = self.sdk_call(api, [id, plugin], if *ty == form { at } else { synthetic });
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

    pub(super) fn flag_operation(
        &mut self,
        left: &ast::Expr,
        op: &str,
        site: SourceSpan,
        right: &ast::Expr,
        at: SourceSpan,
    ) -> ExprId {
        let lhs = self.expr(left);
        let rhs = self.expr(right);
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
            return self.push(at, ty, E::Literal(value), None);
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
        let value = self.sdk_call(api, [lhs, rhs], site);
        self.push(at, ty.clone(), E::Cast { value, target: ty }, None)
    }

    fn sdk_call(&mut self, api: Entry, args: [ExprId; 2], at: SourceSpan) -> ExprId {
        let mut origin = at;
        origin.range.end = origin.range.start;
        let name = NameRef {
            text: api.info.name.clone(),
            span: origin,
        };
        let callee = self.push(
            origin,
            api.info.ty.clone(),
            E::Reference(name.clone()),
            Some(Binding {
                symbol: api.symbol.clone(),
                name,
                definition: api.info.definition,
            }),
        );
        let target = CallTarget {
            dispatch: Dispatch::Global {
                script: api.owner().into(),
            },
            name: api.info.name,
            parameters: api
                .info
                .parameters
                .into_iter()
                .map(|(_, ty, _)| ty)
                .collect(),
        };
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
            api.info.ty,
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
