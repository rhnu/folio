//! Bind values and lvalues with the same receiver and access checks.
use super::{
    Binder, Binding, E, Entry, ExprId, Local, MemberKind, Place, ReceiverKind, SourceSpan, Symbol,
    Type, ast, display, reference,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    Read,
    /// Only the resolved SKSE registration operation can consume a contract.
    EventName,
    Write,
    Update,
}

impl Access {
    fn writes(self) -> bool { matches!(self, Self::Write | Self::Update) }
}

impl Binder<'_> {
    pub(super) fn receiver(&mut self, expr: &ast::Expr) -> ExprId {
        let ast::ExprKind::Name(name) = &expr.kind else {
            return self.expr(expr);
        };
        if self.locals.contains_key(&name.text) {
            return self.expr(expr);
        }
        let at = self.at(name.range);
        let user_name = reference(self.file, name);
        let owner = &self.scope.owner;
        if name.text == "parent" {
            if self.global {
                return self.error(at, "reed.instance-required", "parent requires an instance");
            }
            let Some(parent) = self
                .world
                .exact_script(owner)
                .and_then(|s| s.parent.as_ref())
            else {
                return self.error(at, "reed.parent-required", "this script has no parent");
            };
            let definition = self.world.owner(parent).and_then(|o| o.definition);
            let symbol = Symbol::ParentReceiver {
                script: parent.clone(),
            };
            let ty = Type::Script(parent.clone());
            self.facts
                .record(at, symbol.clone(), ty.clone(), definition, false);
            return self.push(
                at,
                ty,
                E::Reference(user_name.clone()),
                Some(Binding {
                    name: user_name,
                    symbol,
                    definition,
                }),
            );
        }
        if name.text == "self" {
            return self.expr(expr);
        }
        if let Some(qualifier) = self.world.qualifier(self.scope, &name.text) {
            let Some(super::super::Owner { symbol, definition }) = self.world.owner(qualifier)
            else {
                if let Some(message) = self.world.disabled_module(qualifier)
                    && !self.scope.imports.ordinary.contains_key(&name.text)
                {
                    return self.error(at, "reed.skse-disabled", message);
                }
                return self.expr(expr);
            };
            let ty = Type::Script(qualifier.to_owned());
            self.facts
                .record(at, symbol.clone(), ty.clone(), definition, false);
            return self.push(
                at,
                ty,
                E::Reference(user_name.clone()),
                Some(Binding {
                    name: user_name,
                    symbol,
                    definition,
                }),
            );
        }
        self.expr(expr)
    }

    pub(super) fn place(&mut self, expr: &ast::Expr, access: Access) -> ExprId {
        let at = self.at(expr.range);
        match &expr.kind {
            ast::ExprKind::Name(name) => self.name(name, access),
            ast::ExprKind::Member {
                receiver,
                name,
                safe: false,
            } => {
                if let Some(value) = self.variant(receiver, name, at, access) {
                    return value;
                }
                let receiver = self.receiver(receiver);
                self.member(receiver, name, at, access)
            },
            ast::ExprKind::Index {
                receiver,
                index,
                safe: false,
            } => {
                let array = self.expr(receiver);
                if self.exits(array) {
                    return array;
                }
                let index = self.expr(index);
                self.coerce(index, &Type::Int);
                let ty = match self.ty(array) {
                    Type::Array(element) => {
                        // Object slots start empty and can be cleared again.
                        super::nullable(*element)
                    },
                    Type::Error => return self.missing(at),
                    Type::Nullable(_) => {
                        return self.error(
                            at,
                            "reed.nullable-receiver",
                            "check the array for none before indexing",
                        );
                    },
                    _ => {
                        return self.error(at, "reed.array-required", "only arrays can be indexed");
                    },
                };
                self.push(at, ty, E::Place(Place::Element { array, index }), None)
            },
            _ => self.error(
                at,
                "reed.not-assignable",
                "expected a mutable variable, property or array element",
            ),
        }
    }

    fn name(&mut self, name: &ast::Name, access: Access) -> ExprId {
        let at = self.at(name.range);
        if let Some(local) = self.locals.get(&name.text).cloned() {
            return self.local(name, &local, access);
        }
        if name.text == "self" {
            if self.global || access.writes() {
                return self.error(
                    at,
                    "reed.instance-required",
                    "self is available as a value in instance methods only",
                );
            }
            let owner = &self.scope.owner;
            let definition = self.world.owner(owner).and_then(|o| o.definition);
            let symbol = Symbol::SelfReceiver {
                script: owner.clone(),
            };
            let ty = Type::Script(owner.clone());
            let name = reference(self.file, name);
            self.facts
                .record(at, symbol.clone(), ty.clone(), definition, false);
            return self.push(
                at,
                ty,
                E::Reference(name.clone()),
                Some(Binding {
                    name,
                    symbol,
                    definition,
                }),
            );
        }
        if name.text == "parent" {
            return self.error(
                at,
                "reed.parent-context",
                "parent can only qualify a method call",
            );
        }
        let Some(entry) = self.world.value(self.scope, None, &name.text) else {
            return self.error(
                at,
                "reed.unknown-name",
                format!("unknown name {} (spelling is case-sensitive)", name.text),
            );
        };
        self.value(&entry, None, name, at, access)
    }

    fn local(&mut self, name: &ast::Name, local: &Local, access: Access) -> ExprId {
        let at = self.at(name.range);
        let d = &local.declaration;
        if access.writes() && !local.mutable {
            self.facts.conflict(
                at,
                "reed.immutable",
                format!("{} cannot be reassigned", name.text),
                Some(d.span),
            );
        }
        if access != Access::Write && !self.flow.initialized.contains(&d.symbol) {
            self.facts.conflict(
                at,
                "reed.uninitialized",
                format!("{} may be uninitialized", name.text),
                Some(d.span),
            );
        }
        let narrowed = !access.writes()
            && self.flow.present.contains(&d.symbol)
            && matches!(d.ty, Type::Nullable(_));
        let ty = if narrowed {
            super::base(&d.ty).clone()
        } else {
            d.ty.clone()
        };
        self.facts
            .record(at, d.symbol.clone(), ty.clone(), Some(d.span), false);
        let binding = Binding {
            name: reference(self.file, name),
            symbol: d.symbol.clone(),
            definition: Some(d.span),
        };
        let kind = local
            .constant
            .as_ref()
            .map_or(E::Place(Place::Frame), |literal| {
                E::Literal(literal.clone())
            });
        let value = self.push(at, d.ty.clone(), kind, Some(binding.clone()));
        if narrowed {
            return self.push(at, ty, E::AssumeSome(value), Some(binding));
        }
        value
    }

    pub(super) fn member(
        &mut self,
        receiver: ExprId,
        name: &ast::Name,
        at: SourceSpan,
        access: Access,
    ) -> ExprId {
        let ty = self.ty(receiver);
        let here = self.at(name.range);
        let kind = self.nodes[receiver].receiver_kind();
        match ty {
            Type::Array(_) if name.text == "Length" && !access.writes() => {
                let name = reference(self.file, name);
                let symbol = Symbol::Intrinsic {
                    name: name.text.clone(),
                };
                self.facts
                    .record(here, symbol.clone(), Type::Int, None, false);
                self.push(
                    at,
                    Type::Int,
                    E::ArrayLength {
                        array: receiver,
                        name: name.clone(),
                    },
                    Some(Binding {
                        symbol,
                        name,
                        definition: None,
                    }),
                )
            },
            Type::Script(ref owner) if kind != ReceiverKind::Parent => {
                let Some(entry) = self.world.entry(owner, &name.text, false) else {
                    return self.error(
                        here,
                        "reed.unknown-member",
                        format!("no member {}.{}", owner, name.text),
                    );
                };
                self.value(&entry, Some(receiver), name, at, access)
            },
            Type::Nullable(_) => self.error(
                here,
                "reed.nullable-receiver",
                "check for none or use ?. before accessing a member",
            ),
            Type::Never => receiver,
            Type::Error => self.missing(at),
            _ => self.error(
                here,
                "reed.unknown-member",
                format!("{} has no accessible member {}", display(&ty), name.text),
            ),
        }
    }

    pub(super) fn value(
        &mut self,
        entry: &Entry,
        receiver: Option<ExprId>,
        name: &ast::Name,
        at: SourceSpan,
        access: Access,
    ) -> ExprId {
        let here = self.at(name.range);
        self.facts.reference(here, entry);
        let caller = &self.scope.owner;
        if entry.callable() {
            return self.error(
                here,
                "reed.call-required",
                format!("{} must be called", name.text),
            );
        }
        if !entry.visible(caller)
            || (access != Access::Write && !entry.readable(caller))
            || (access.writes() && !entry.writable(caller))
        {
            self.facts.conflict(
                here,
                "reed.inaccessible-member",
                format!("{} does not permit this access from {caller}", name.text),
                entry.info.definition,
            );
        }
        let user_name = reference(self.file, name);
        let binding = Binding {
            name: user_name,
            symbol: entry.symbol.clone(),
            definition: entry.info.definition,
        };
        let kind = receiver.map(|id| self.nodes[id].receiver_kind());
        if matches!(entry.symbol, Symbol::Enum { .. }) {
            return self.error(
                here,
                "reed.variant-required",
                "select an enumeration member with .",
            );
        }
        if let Symbol::Form { script, name } = &entry.symbol {
            if kind.is_some_and(|k| k != ReceiverKind::Script) {
                return self.error(
                    here,
                    "reed.form-qualifier",
                    "qualify a form with its declaring script or module",
                );
            }
            return self.read_form(script, name, &entry.info.ty, at);
        }
        if matches!(entry.symbol, Symbol::ModEvent { .. }) && access != Access::EventName {
            return self.error(
                here,
                "reed.mod-event-context",
                "pass a module event directly to SKSE RegisterForModEvent or UnregisterForModEvent",
            );
        }
        if let Some(constant) = &entry.constant {
            if matches!(kind, Some(ReceiverKind::Instance | ReceiverKind::SelfRef)) {
                return self.error(
                    here,
                    "reed.constant-qualifier",
                    "qualify a constant with its declaring script or module",
                );
            }
            return self.push(
                at,
                entry.info.ty.clone(),
                E::Literal(constant.clone()),
                Some(binding),
            );
        }
        if kind == Some(ReceiverKind::Script) || (receiver.is_none() && self.global) {
            return self.error(
                here,
                "reed.instance-required",
                "this member needs an instance",
            );
        }
        let own = entry.owner() == caller && matches!(kind, None | Some(ReceiverKind::SelfRef));
        let place = match entry.info.kind {
            MemberKind::Variable if own => Place::Field,
            MemberKind::Variable => {
                return self.error(
                    here,
                    "reed.foreign-field",
                    "fields are accessible only through self",
                );
            },
            MemberKind::Property if own && entry.info.property.auto() => {
                Place::AutoProperty { read_only: false }
            },
            _ => Place::Property { receiver },
        };
        self.push(at, entry.info.ty.clone(), E::Place(place), Some(binding))
    }
}
