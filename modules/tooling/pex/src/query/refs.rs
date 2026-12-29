//! Conservative flow of constants and Form results through assignments.
//! Never carry a possibly stale value over a control-flow join or frame write.
use std::collections::{HashMap, HashSet};

use super::{Call, Frame, Hit, Op, PexInstruction, Query, Value, contains, destination};

#[derive(Default, Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefKind {
    #[default]
    Any,
    Call,
    Read,
    Write,
    Event,
    Form,
}

#[derive(Default, Debug)]
pub struct RefFilter<'a> {
    pub kind: RefKind,
    pub name: Option<&'a str>,
    pub plugin: Option<&'a str>,
    pub form_id: Option<u32>,
}

impl RefFilter<'_> {
    fn includes(&self, kind: RefKind) -> bool { self.kind == RefKind::Any || self.kind == kind }

    fn matches(&self, hit: &Hit) -> bool {
        self.name.is_none_or(|name| contains(&hit.value, name))
            && self.plugin.is_none_or(|file| {
                hit.plugin
                    .as_deref()
                    .is_some_and(|name| name.eq_ignore_ascii_case(file))
            })
            && self.form_id.is_none_or(|id| hit.form_id == Some(id))
    }
}

#[derive(Clone, Copy)]
struct Form<'a> {
    origin: usize,
    id: Option<u32>,
    id_evidence: &'static str,
    plugin: Option<&'a str>,
    plugin_evidence: Option<&'static str>,
}

#[derive(Clone, Copy)]
enum Fact<'a> {
    Integer(i32),
    Text(&'a str),
    Form(Form<'a>),
}

type Facts<'a> = HashMap<String, Fact<'a>>;

impl Query<'_> {
    /// Look up calls, variable/property uses, event registrations and form
    /// lookups. An explicit plugin or `FormID` only matches known operand values.
    pub fn refs(&self, filter: &RefFilter<'_>) -> Vec<Hit> {
        let mut hits = Vec::new();
        for frame in self.frames() {
            frame.references(filter, &mut |hit| {
                if filter.matches(&hit) {
                    hits.push(hit);
                }
            });
        }
        hits
    }
}

impl<'a> Frame<'a> {
    fn fact(&self, value: Option<&Value>, facts: &Facts<'a>) -> Option<Fact<'a>> {
        Some(match value? {
            Value::Integer(n) => Fact::Integer(*n),
            Value::String(id) => Fact::Text(self.file.resolve_string(*id)?),
            Value::Identifier(id) => {
                *facts.get(&self.file.resolve_string(*id)?.to_ascii_lowercase())?
            },
            _ => return None,
        })
    }

    fn references(&self, filter: &RefFilter<'_>, emit: &mut impl FnMut(Hit)) {
        let code = &self.function.instructions;
        let targets: HashSet<_> = code
            .iter()
            .enumerate()
            .filter_map(|(pc, inst)| inst.branch_target(pc))
            .collect();
        let mut facts = Facts::new();
        if filter.includes(RefKind::Event)
            && self.state.is_some()
            && !self.function.is_global
            && self
                .name
                .get(..2)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("On"))
            && self
                .file
                .resolve_string(self.function.return_type_name)
                .is_some_and(|ty| ty.eq_ignore_ascii_case("None"))
        {
            let mut hit = self
                .hit("event", &self.name, None)
                .with_detail("possible handler based on name and signature");
            hit.evidence = Some("inferred");
            emit(hit);
        }
        for (pc, inst) in code.iter().enumerate() {
            if targets.contains(&pc) {
                facts.clear();
            }
            if filter.includes(RefKind::Read) || filter.includes(RefKind::Write) {
                self.accesses(pc, inst, filter, emit);
            }
            let dest = destination(inst.opcode).and_then(|index| inst.arguments.get(index));
            let next = match inst.opcode {
                Op::Assign => self.fact(inst.arguments.get(1), &facts),
                Op::Cast => {
                    let fact = self.fact(inst.arguments.get(1), &facts);
                    let ty = dest
                        .and_then(|&operand| self.ty(operand))
                        .unwrap_or_default();
                    match fact {
                        Some(Fact::Form(_))
                            if !ty.is_empty()
                                && !super::deps::primitive(ty)
                                && !ty.ends_with("[]") =>
                        {
                            fact
                        },
                        Some(Fact::Integer(_)) if ty.eq_ignore_ascii_case("Int") => fact,
                        Some(Fact::Text(_)) if ty.eq_ignore_ascii_case("String") => fact,
                        _ => None,
                    }
                },
                Op::CallStatic | Op::CallParent | Op::CallMethod => {
                    self.call_references(pc, inst, filter, &facts, emit)
                },
                _ => None,
            };
            if matches!(
                inst.opcode,
                Op::CallMethod | Op::CallParent | Op::CallStatic | Op::PropGet | Op::PropSet
            ) {
                // Re-entrant calls and accessors can change script fields.
                facts.retain(|name, _| self.slots.contains_key(name));
            }
            if let Some(name) = dest
                .and_then(|&value| self.ident(value))
                .map(str::to_ascii_lowercase)
            {
                if let Some(fact) = next {
                    facts.insert(name, fact);
                } else {
                    facts.remove(&name);
                }
            }
            if matches!(inst.opcode, Op::Jmp | Op::Return) {
                facts.clear();
            }
        }
    }

    /// Report calls and event registrations before the call invalidates fields.
    /// A form lookup can also provide a value for a later receiver or argument.
    fn call_references(
        &self,
        pc: usize,
        inst: &PexInstruction,
        filter: &RefFilter<'_>,
        facts: &Facts<'a>,
        emit: &mut impl FnMut(Hit),
    ) -> Option<Fact<'a>> {
        let call = self.call(inst)?;
        let args = &inst.variadic_arguments;
        if filter.includes(RefKind::Event) {
            self.events(pc, &call, args, facts, emit);
        }
        let form = if inst.opcode == Op::CallStatic {
            self.form(pc, &call, args, facts)
        } else {
            None
        };
        if filter.includes(RefKind::Call) || filter.includes(RefKind::Form) {
            let kind = if form.is_some() && filter.kind != RefKind::Call {
                "form"
            } else {
                "call"
            };
            let base = self.hit(kind, call.qualified(), Some(pc));
            if let Some(origin) = form {
                emit(self.with_form(base, origin, None));
            } else {
                let receiver = (inst.opcode == Op::CallMethod)
                    .then(|| inst.arguments.get(1))
                    .flatten();
                let mut linked = false;
                for (index, operand) in std::iter::once(receiver)
                    .chain(args.iter().map(Some))
                    .enumerate()
                {
                    if let Some(Fact::Form(origin)) = self.fact(operand, facts) {
                        let role = if index == 0 {
                            "receiver".to_owned()
                        } else {
                            format!("argument {index}")
                        };
                        emit(self.with_form(base.clone(), origin, Some(role)));
                        linked = true;
                    }
                }
                if !linked && filter.includes(RefKind::Call) {
                    emit(base);
                }
            }
        }
        form.map(Fact::Form)
    }

    fn accesses(
        &self,
        pc: usize,
        inst: &PexInstruction,
        filter: &RefFilter<'_>,
        emit: &mut impl FnMut(Hit),
    ) {
        let op = inst.opcode;
        let first = match op {
            Op::CallStatic => 2,
            Op::CallMethod | Op::CallParent | Op::PropGet | Op::PropSet => 1,
            _ => 0,
        };
        if matches!(op, Op::PropGet | Op::PropSet)
            && let Some(name) = inst.arguments.first().and_then(|&item| self.ident(item))
        {
            let write = op == Op::PropSet;
            if filter.includes(if write { RefKind::Write } else { RefKind::Read }) {
                emit(
                    self.hit(if write { "write" } else { "read" }, name, Some(pc))
                        .with_detail(op.name()),
                );
            }
        }
        let mut seen = HashSet::new();
        for (index, operand) in inst
            .arguments
            .iter()
            .chain(&inst.variadic_arguments)
            .enumerate()
            .skip(first)
        {
            let Some(name) = self.ident(*operand) else {
                continue;
            };
            if name.eq_ignore_ascii_case("self") {
                continue;
            }
            let key = name.to_ascii_lowercase();
            let write = destination(op) == Some(index) || (op == Op::ArraySetElement && index == 0);
            if !seen.insert((key.clone(), write))
                || !filter.includes(if write { RefKind::Write } else { RefKind::Read })
            {
                continue;
            }
            let property = (!self.slots.contains_key(&key))
                .then(|| self.object.auto.get(&key))
                .flatten();
            let role = if write { "write" } else { "read" };
            if let Some(property) = property {
                emit(
                    self.hit(role, *property, Some(pc))
                        .with_detail(format!("Auto storage {name}")),
                );
            } else if !name.starts_with("::") || filter.name.is_some() {
                emit(self.hit(role, name, Some(pc)).with_detail(op.name()));
            }
        }
    }

    fn form(
        &self,
        pc: usize,
        call: &Call<'_>,
        args: &[Value],
        facts: &Facts<'a>,
    ) -> Option<Form<'a>> {
        if !call.owner?.eq_ignore_ascii_case("Game") {
            return None;
        }
        let from_file = call.name.eq_ignore_ascii_case("GetFormFromFile");
        if !from_file
            && !call.name.eq_ignore_ascii_case("GetForm")
            && !call.name.eq_ignore_ascii_case("GetFormEx")
        {
            return None;
        }
        let id = match self.fact(args.first(), facts) {
            Some(Fact::Integer(value)) => Some(value.cast_unsigned()),
            _ => None,
        };
        let plugin = match self.fact(args.get(1), facts) {
            Some(Fact::Text(value)) if from_file => Some(value),
            _ => None,
        };
        Some(Form {
            origin: pc,
            id,
            plugin,
            id_evidence: evidence(args.first(), id.is_some()),
            plugin_evidence: from_file.then(|| evidence(args.get(1), plugin.is_some())),
        })
    }

    fn with_form(&self, mut hit: Hit, form: Form<'_>, usage: Option<String>) -> Hit {
        hit.form_id = form.id;
        hit.form_evidence = Some(form.id_evidence);
        hit.plugin = form.plugin.map(str::to_owned);
        hit.plugin_evidence = form.plugin_evidence;
        hit.evidence = Some(
            if form.id_evidence == "unknown" || form.plugin_evidence == Some("unknown") {
                "unknown"
            } else if usage.is_some()
                || form.id_evidence == "inferred"
                || form.plugin_evidence == Some("inferred")
            {
                "inferred"
            } else {
                "literal"
            },
        );
        if let Some(usage) = usage {
            hit.origin_instruction = Some(form.origin);
            hit.origin_offset = self.offsets.get(form.origin).copied();
            hit.detail = Some(format!(
                "{usage} from form lookup at instruction {}",
                form.origin
            ));
        }
        hit
    }

    fn events(
        &self,
        pc: usize,
        call: &Call<'_>,
        args: &[Value],
        facts: &Facts<'a>,
        emit: &mut impl FnMut(Hit),
    ) {
        let slots: &[usize] = match call.name.to_ascii_lowercase().as_str() {
            "registerformodevent" => &[0, 1],
            "sendmodevent" | "unregisterformodevent" => &[0],
            "registerforanimationevent" | "unregisterforanimationevent" | "sendanimationevent" => {
                &[1]
            },
            "create"
                if call
                    .owner
                    .is_some_and(|name| name.eq_ignore_ascii_case("ModEvent")) =>
            {
                &[0]
            },
            _ => return,
        };
        for &index in slots {
            let value = match self.fact(args.get(index), facts) {
                Some(Fact::Text(name)) => Some(name),
                _ => None,
            };
            let role = if index == 1 && slots.len() == 2 {
                "callback"
            } else {
                "event"
            };
            let mut hit = self
                .hit("event", value.unwrap_or("<unknown>"), Some(pc))
                .with_detail(format!("{} {role}", call.qualified()));
            hit.evidence = Some(evidence(args.get(index), value.is_some()));
            emit(hit);
        }
    }
}

fn evidence(operand: Option<&Value>, known: bool) -> &'static str {
    if !known {
        "unknown"
    } else if matches!(operand, Some(Value::Identifier(_))) {
        "inferred"
    } else {
        "literal"
    }
}
