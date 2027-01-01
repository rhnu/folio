//! Resolve call targets once. Preserve written argument order separately from
//! parameter slots, so later evaluation and inlining have identical effects.
use folio_hir::{Argument, CallTarget, Dispatch};

use super::{
    super::Import, Binder, Binding, E, Entry, ExprId, ParameterDefault, ReceiverKind, SourceSpan,
    Symbol, Type, ast, display, places::Access, reference,
};

struct Callable {
    name: String,
    symbol: Symbol,
    definition: Option<SourceSpan>,
    dispatch: Dispatch,
    extension_receiver: Option<ExprId>,
    accepts_mod_event: bool,
    result: Type,
    parameters: Vec<(String, Type, ParameterDefault)>,
}

impl Binder<'_> {
    /// An implicit receiver and a parent dispatch both act on the current instance.
    pub(super) fn method_owner(&self, receiver: Option<ExprId>) -> &str {
        if let Some(id) = receiver
            && self.nodes[id].receiver_kind() != ReceiverKind::Parent
            && let Type::Script(name) = self.nodes[id].result_type()
        {
            return name;
        }
        &self.scope.owner
    }

    /// These forms select declarations in the owning script's namespaces.
    /// The argument is a reference for navigation, never an evaluated operand.
    fn runtime_name(
        &mut self,
        operator: ast::NameOperator,
        args: &[ast::Argument],
        at: SourceSpan,
    ) -> ExprId {
        let [
            ast::Argument {
                label: None, value, ..
            },
        ] = args
        else {
            return self.error(
                at,
                "reed.name-argument",
                "expected one name without an argument label",
            );
        };
        let (qualifier, name) = match &value.kind {
            ast::ExprKind::Name(name) => (None, name),
            ast::ExprKind::Member {
                receiver,
                name,
                safe: false,
            } if let ast::ExprKind::Name(qualifier) = &receiver.kind => (Some(qualifier), name),
            _ => {
                return self.error(
                    self.at(value.range),
                    "reed.name-argument",
                    "expected a callback or state name, optionally qualified by its script",
                );
            },
        };
        let Some(script) = self
            .world
            .runtime_owner(self.scope, qualifier.map(|q| q.text.as_str()))
        else {
            let (code, message) = match operator {
                ast::NameOperator::Callback => {
                    ("reed.callback-owner", "nameof requires a script name")
                },
                ast::NameOperator::State => ("reed.state-owner", "stateof requires a script name"),
            };
            return self.error(qualifier.map_or(at, |q| self.at(q.range)), code, message);
        };
        if let Some(q) = qualifier {
            self.facts.record(
                self.at(q.range),
                Symbol::Script(script.name.clone()),
                Type::Script(script.name.clone()),
                script.definition,
                false,
            );
        }
        match operator {
            ast::NameOperator::Callback => self.callback_name(&script.name, name, at),
            ast::NameOperator::State => self.state_name(&script.name, name, at),
        }
    }

    fn callback_name(&mut self, owner: &str, name: &ast::Name, at: SourceSpan) -> ExprId {
        let site = self.at(name.range);
        let Some(entry) = self.world.entry(owner, &name.text, true) else {
            return self.error(
                site,
                "reed.unknown-function",
                format!("no function or event {owner}.{}", name.text),
            );
        };
        self.facts.reference(site, &entry);
        if !entry.external_callback() {
            self.facts.conflict(
                site,
                "reed.callback-required",
                "nameof requires an exported instance function or event",
                entry.info.definition,
            );
            return self.missing(at);
        }
        let id = self.literal(at, format!("\"{}\"", entry.runtime()).into());
        self.nodes[id].binding = Some(Binding {
            name: reference(self.file, name),
            symbol: entry.symbol,
            definition: entry.info.definition,
        });
        id
    }

    fn state_name(&mut self, owner: &str, name: &ast::Name, at: SourceSpan) -> ExprId {
        let site = self.at(name.range);
        let Some((declaring, definition)) = self.world.state_declaration(owner, &name.text) else {
            return self.error(
                site,
                "reed.unknown-state",
                format!("no state {} declared in {owner}", name.text),
            );
        };
        let symbol = Symbol::State {
            script: declaring.into(),
            name: name.text.clone(),
        };
        self.facts
            .record(site, symbol.clone(), Type::Void, definition, false);
        let id = self.literal(at, format!("\"{}\"", name.text).into());
        self.nodes[id].binding = Some(Binding {
            name: reference(self.file, name),
            symbol,
            definition,
        });
        id
    }

    pub(super) fn call(
        &mut self,
        receiver: Option<ExprId>,
        name: &ast::Name,
        args: &[ast::Argument],
        at: SourceSpan,
    ) -> ExprId {
        if receiver.is_none()
            && let Some(operator) = ast::NameOperator::from_word(&name.text)
        {
            return self.runtime_name(operator, args, at);
        }
        if let Some(id) = receiver
            && self.exits(id)
        {
            return id;
        }
        let here = self.at(name.range);
        let Some(mut target) = self.callable(receiver, name) else {
            for arg in args {
                self.expr(&arg.value);
            }
            return self.missing(at);
        };
        let mut seen = vec![false; target.parameters.len()];
        let arguments = self.arguments(&mut target, args, &mut seen);
        let user_name = reference(self.file, name);
        let binding = Binding {
            name: user_name.clone(),
            symbol: target.symbol.clone(),
            definition: target.definition,
        };
        self.facts.record(
            here,
            binding.symbol.clone(),
            target.result.clone(),
            binding.definition,
            false,
        );
        let callee_kind = match receiver {
            Some(owner) => E::Member {
                owner,
                name: user_name,
            },
            None => E::Reference(user_name),
        };
        let callee_span = if let Some(owner) = receiver {
            self.at(super::TextRange {
                start: self.nodes[owner].span.range.start,
                end: here.range.end,
            })
        } else {
            here
        };
        let callee = self.push(
            callee_span,
            target.result.clone(),
            callee_kind,
            Some(binding),
        );
        if target.accepts_mod_event {
            self.check_mod_event(receiver, &arguments);
        }
        if matches!(&target.symbol, Symbol::Intrinsic { name } if name == "GotoState")
            && let Some(state) = arguments.iter().find(|arg| arg.parameter == Some(0))
        {
            self.check_state_target(receiver, state.value);
        }
        let mut defaults = vec![None; target.parameters.len()];
        for (index, (param, ty, default)) in target.parameters.iter().enumerate() {
            if seen[index] {
                continue;
            }
            match default {
                ParameterDefault::Literal(value) => {
                    defaults[index] = Some((ty.clone(), value.clone()));
                },
                ParameterDefault::Required => self.facts.error(
                    here,
                    "reed.missing-argument",
                    format!("missing argument {param}"),
                ),
                ParameterDefault::Unknown => self.facts.error(
                    here,
                    "reed.unknown-default",
                    format!("provide {param} explicitly. PEX does not preserve parameter defaults"),
                ),
            }
        }
        let target_info = CallTarget {
            name: target.name,
            dispatch: target.dispatch,
            parameters: target.parameters.into_iter().map(|(_, ty, _)| ty).collect(),
        };
        self.push(
            at,
            target.result,
            E::Call {
                callee,
                target: Some(target_info),
                arguments,
                parameter_defaults: defaults,
            },
            None,
        )
    }

    fn specialize_call(
        &mut self,
        target: &mut Callable,
        arguments: &[Argument],
        family: super::super::specialize::Family,
    ) {
        let Some(first) = arguments.iter().find(|arg| arg.parameter == Some(0)) else {
            target.result = Type::Error;
            return;
        };
        let ty = self.ty(first.value);
        let Some((parameter, result)) = family.signature(&ty, &target.result) else {
            if !matches!(ty, Type::Error | Type::Never) {
                self.facts.error(
                    self.nodes[first.value].span,
                    "reed.type-mismatch",
                    format!("expected {}, found {}", family.expected(), display(&ty)),
                );
            }
            target.result = Type::Error;
            return;
        };
        let instance = super::super::specialize::Instance {
            definition: target.definition.expect("embedded function"),
            parameter,
            result,
        };
        target.name = instance.runtime(&target.name);
        target.result = instance.result.clone();
        for (_, ty, _) in &mut target.parameters {
            ty.clone_from(&instance.parameter);
        }
        for arg in arguments.iter().filter(|arg| arg.parameter.is_some()) {
            self.coerce(arg.value, &instance.parameter);
        }
        self.facts.instances.insert(target.name.clone(), instance);
    }

    fn arguments(
        &mut self,
        target: &mut Callable,
        args: &[ast::Argument],
        seen: &mut [bool],
    ) -> Vec<Argument> {
        // A named call may supply the type-selecting parameter last.
        let family = self.world.template(target.definition);
        let mut named = false;
        let offset = usize::from(target.extension_receiver.is_some());
        let mut arguments = Vec::with_capacity(args.len() + offset);
        if let Some(value) = target.extension_receiver {
            if family.is_none() {
                self.coerce(value, &target.parameters[0].1);
            }
            seen[0] = true;
            arguments.push(Argument {
                value,
                label: None,
                parameter: Some(0),
            });
        }
        for (index, arg) in args.iter().enumerate() {
            let ordinal = index + offset;
            let location = self.at(arg.range);
            let label = arg.label_site().map(|(text, range)| super::NameRef {
                text: text.to_owned(),
                span: self.at(range),
            });
            let parameter = if let Some(label) = &label {
                named = true;
                let slot = target
                    .parameters
                    .iter()
                    .position(|(n, ..)| n == &label.text);
                if slot.is_none() {
                    self.facts.error(
                        label.span,
                        "reed.unknown-argument",
                        format!("no parameter named {}", label.text),
                    );
                }
                slot
            } else {
                if named {
                    self.facts.error(
                        location,
                        "reed.argument-order",
                        "positional arguments must precede named arguments",
                    );
                }
                if ordinal < target.parameters.len() {
                    Some(ordinal)
                } else {
                    self.facts
                        .error(location, "reed.too-many-arguments", "extra argument");
                    None
                }
            };
            let expected = parameter
                .filter(|_| family.is_none())
                .map(|index| &target.parameters[index].1);
            let value = if target.accepts_mod_event
                && parameter == Some(0)
                && matches!(
                    &arg.value.kind,
                    ast::ExprKind::Name(_) | ast::ExprKind::Member { safe: false, .. }
                ) {
                self.place(&arg.value, Access::EventName)
            } else {
                self.expr_expected(&arg.value, expected)
            };
            if let Some(index) = parameter {
                let (parameter_name, ty, _) = &target.parameters[index];
                if std::mem::replace(&mut seen[index], true) {
                    self.facts.error(
                        location,
                        "reed.duplicate-argument",
                        format!("{parameter_name} is supplied twice"),
                    );
                }
                if let Some(label) = &label {
                    self.record_label(target, index, label.span);
                }
                if family.is_none() {
                    self.coerce(value, ty);
                }
            }
            arguments.push(Argument {
                value,
                label,
                parameter,
            });
        }
        if let Some(family) = family {
            self.specialize_call(target, &arguments, family);
        }
        arguments
    }

    fn record_label(&mut self, target: &Callable, index: usize, span: SourceSpan) {
        if let Some(function) = target.definition {
            self.facts.labels.push(super::super::Label {
                span,
                function,
                index,
            });
        } else {
            let (name, ty, _) = &target.parameters[index];
            let symbol = Symbol::Parameter {
                owner: Box::new(target.symbol.clone()),
                name: name.clone(),
            };
            self.facts.record(span, symbol, ty.clone(), None, false);
        }
    }

    fn callable(&mut self, receiver: Option<ExprId>, name: &ast::Name) -> Option<Callable> {
        let here = self.at(name.range);
        let receiver_ty = receiver.map(|id| self.ty(id));
        let receiver_kind = receiver.map(|id| self.nodes[id].receiver_kind());
        let caller = &self.scope.owner;
        let mut imported = false;
        if matches!(receiver_ty, Some(Type::Error)) {
            return None;
        }
        if matches!(receiver_ty, Some(Type::Nullable(_))) {
            self.facts.error(
                here,
                "reed.nullable-receiver",
                "check for none or use ?. before calling this method",
            );
            return None;
        }
        let mut entry = match &receiver_ty {
            Some(Type::Script(owner)) => self.world.entry(owner, &name.text, true),
            None => self.world.entry(caller, &name.text, true),
            _ => None,
        };
        if receiver.is_none() {
            if self.locals.contains_key(&name.text) {
                self.facts.error(
                    here,
                    "reed.not-callable",
                    "a local variable is not callable",
                );
                return None;
            }
            if entry.is_none()
                && let Some(Import::Member(owner, member)) =
                    self.scope.imports.ordinary.get(&name.text)
            {
                imported = true;
                entry = self.world.entry(owner, member, true);
                if entry.is_none() && self.world.unavailable_helper(owner, member).is_some() {
                    // The import already names the unavailable SDK operation.
                    return None;
                }
            }
        }
        // Only an instance method claims a receiver call. A global with the
        // same name remains available through its script qualifier.
        let instance = matches!(
            receiver_kind,
            Some(ReceiverKind::Instance | ReceiverKind::SelfRef)
        );
        let entry = match entry {
            Some(method) if !instance || (method.callable() && !method.info.global) => {
                return self.member_call(method, receiver, receiver_kind, imported, here);
            },
            other => other,
        };
        if let Some(Type::Script(owner)) = &receiver_ty
            && let Some(message) = self.world.unavailable_helper(owner, &name.text)
        {
            self.facts.error(here, "reed.library-api", message);
            return None;
        }
        if let Some(intrinsic) = crate::intrinsic_signature(
            &name.text,
            receiver_ty
                .as_ref()
                .map(|ty| (ty, crate::SourceLanguage::Reed)),
        ) && intrinsic.callable
            && intrinsic.name == name.text
        {
            return self.intrinsic_call(intrinsic, receiver, receiver_kind, here);
        }
        if instance
            && let (Some(id), Some(ty)) = (receiver, &receiver_ty)
            && *ty != Type::None
        {
            let mut matches = self.world.extensions(self.scope, &name.text, ty);
            if let Some(first) = matches.next() {
                return self.extension_call(id, first, matches.next(), here);
            }
        }
        if let Some(entry) = entry {
            return self.member_call(entry, receiver, receiver_kind, imported, here);
        }
        let owner = receiver_ty.as_ref().map_or_else(|| caller.clone(), display);
        self.facts.error(
            here,
            "reed.unknown-function",
            format!(
                "no function {owner}.{} (spelling is case-sensitive)",
                name.text
            ),
        );
        None
    }

    fn extension_call(
        &mut self,
        receiver: ExprId,
        first: Entry,
        conflict: Option<Entry>,
        at: SourceSpan,
    ) -> Option<Callable> {
        if let Some(other) = conflict {
            self.facts.error(
                at,
                "reed.ambiguous-extension",
                format!(
                    "both {}.{} and {}.{} apply to {}. Use an import alias to select one",
                    first.owner(),
                    first.info.name,
                    other.owner(),
                    other.info.name,
                    display(self.nodes[receiver].result_type())
                ),
            );
            return None;
        }
        let mut target = self.member_call(first, None, None, true, at)?;
        target.extension_receiver = Some(receiver);
        Some(target)
    }

    fn intrinsic_call(
        &mut self,
        intrinsic: crate::IntrinsicSignature,
        receiver: Option<ExprId>,
        kind: Option<ReceiverKind>,
        at: SourceSpan,
    ) -> Option<Callable> {
        if (receiver.is_none() && self.global)
            || matches!(kind, Some(ReceiverKind::Script | ReceiverKind::Parent))
        {
            self.facts.error(
                at,
                "reed.instance-required",
                "this operation needs an instance",
            );
            return None;
        }
        let dispatch = if let Some(array) =
            receiver.filter(|&id| matches!(self.nodes[id].result_type(), Type::Array(_)))
        {
            Dispatch::ArrayFind {
                array,
                reverse: intrinsic.name == "RFind",
            }
        } else {
            Dispatch::Method { receiver }
        };
        Some(Callable {
            symbol: Symbol::Intrinsic {
                name: intrinsic.name.clone(),
            },
            name: intrinsic.name,
            extension_receiver: None,
            accepts_mod_event: false,
            definition: None,
            dispatch,
            result: intrinsic.result,
            parameters: intrinsic.parameters,
        })
    }

    fn member_call(
        &mut self,
        entry: Entry,
        receiver: Option<ExprId>,
        kind: Option<ReceiverKind>,
        imported: bool,
        at: SourceSpan,
    ) -> Option<Callable> {
        let caller = &self.scope.owner;
        if !entry.callable() {
            self.facts.conflict(
                at,
                "reed.not-callable",
                format!("{} is not a function or event", entry.info.name),
                entry.info.definition,
            );
            return None;
        }
        let visible = entry.visible(caller);
        if !visible {
            self.facts.conflict(
                at,
                "reed.inaccessible-member",
                format!("{} is private to {}", entry.info.name, entry.owner()),
                entry.info.definition,
            );
        }
        if entry.inline == Some(folio_hir::InlinePolicy::Always)
            && kind == Some(ReceiverKind::Instance)
        {
            self.facts.conflict(
                at,
                "reed.inline-dispatch",
                "this inline method can only be expanded on the current instance",
                entry.info.definition,
            );
        }
        let dispatch = if entry.info.global {
            if receiver.is_some() && kind != Some(ReceiverKind::Script) {
                self.facts.error(
                    at,
                    "reed.global-receiver",
                    "use a script or module name to call a global function",
                );
            }
            Dispatch::Global {
                script: entry.owner().into(),
            }
        } else {
            if kind == Some(ReceiverKind::Script) || imported || (receiver.is_none() && self.global)
            {
                self.facts.error(
                    at,
                    "reed.instance-required",
                    "an instance function requires a receiver",
                );
            }
            match kind {
                Some(ReceiverKind::Parent) => Dispatch::Parent,
                Some(ReceiverKind::SelfRef) => Dispatch::Method { receiver: None },
                _ => Dispatch::Method { receiver },
            }
        };
        let foreign_result = entry.foreign_result(kind);
        Some(Callable {
            accepts_mod_event: entry.accepts_mod_event(),
            extension_receiver: None,
            name: entry.runtime().to_owned(),
            symbol: entry.symbol,
            definition: entry.info.definition,
            dispatch,
            // Keep the definition for navigation, but never use a different
            // owner's private inference to determine this caller's type.
            result: if !visible {
                Type::Error
            } else if foreign_result {
                super::nullable(entry.info.ty)
            } else {
                entry.info.ty
            },
            parameters: entry.info.parameters,
        })
    }
}
