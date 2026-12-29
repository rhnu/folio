//! Declaration, literal, and instruction search share a physical selection.
use super::{Frame, Hit, Op, PexFile, PexMemberKind, Query, Value, contains, text};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FindKind {
    #[default]
    Any,
    Script,
    State,
    Member,
    Opcode,
    String,
    Constant,
    Property,
    Call,
}

impl FindKind {
    fn includes(self, kind: Self) -> bool { self == Self::Any || self == kind }
}

impl Query<'_> {
    /// Match names and literals as case-insensitive substrings. Hexadecimal
    /// integers are compared as all 32 bits, including signed Papyrus values.
    pub fn find(&self, kind: FindKind, needle: &str) -> Vec<Hit> {
        let file = &self.inspection.file;
        let mut hits = Vec::new();
        for (index, object) in self.objects() {
            let emit = |tag, value: &str| Hit::named(tag, value).in_object(object.name);
            if kind.includes(FindKind::Script) && contains(object.name, needle) {
                hits.push(emit("script", object.name));
            }
            if kind.includes(FindKind::State) {
                for (state, item) in object.body.states.iter().enumerate() {
                    let name = text(file, item.name);
                    if self.selected.as_ref().is_some_and(|ids| !ids.iter().any(|id|
                        id.object == index && matches!(id.kind, PexMemberKind::State { state: selected, .. } if state == selected)
                    )) { continue; }
                    if contains(name, needle) {
                        let mut hit = emit("state", name);
                        hit.state = Some(name.to_owned());
                        hits.push(hit);
                    }
                }
            }
            if kind.includes(FindKind::Property) || kind == FindKind::Member {
                for (property, item) in object.body.properties.iter().enumerate() {
                    if self.selected.as_ref().is_some_and(|ids| {
                        !ids.iter().any(|id| {
                            id.object == index
                                && matches!(id.kind, PexMemberKind::Getter { property: selected } |
                            PexMemberKind::Setter { property: selected } if property == selected)
                        })
                    }) {
                        continue;
                    }
                    let name = text(file, item.name);
                    if contains(name, needle) {
                        hits.push(emit("property", name));
                    }
                }
            }
            if self.selected.is_none() {
                for variable in &object.body.variables {
                    let name = text(file, variable.name);
                    if kind.includes(FindKind::Member) && contains(name, needle) {
                        hits.push(emit("variable", name));
                    }
                    if let Some((tag, value)) = literal(file, kind, needle, variable.default_value)
                    {
                        hits.push(
                            emit(tag, &value).with_detail(format!("initial value of {name}")),
                        );
                    }
                }
            }
        }
        for frame in self.frames() {
            frame.search(kind, needle, &mut hits);
        }
        // A table search also finds unreferenced entries and distinct indices
        // with the same spelling. These have no location within a member.
        if kind == FindKind::String
            && self.selected.is_none()
            && self.objects.len() == file.objects.len()
        {
            for (index, value) in file.string_table().iter().enumerate() {
                if contains(value, needle) {
                    hits.push(
                        Hit::named("string-table", value).with_detail(format!("string #{index}")),
                    );
                }
            }
        }
        hits
    }
}

impl Frame<'_> {
    fn search(&self, kind: FindKind, needle: &str, hits: &mut Vec<Hit>) {
        if kind.includes(FindKind::Member) && contains(&self.name, needle) {
            hits.push(self.hit("member", &self.name, None));
        }
        for (pc, inst) in self.function.instructions.iter().enumerate() {
            let op = inst.opcode;
            if kind.includes(FindKind::Opcode)
                && (contains(op.name(), needle) || contains(op.ck_name(), needle))
            {
                hits.push(self.hit("opcode", op.name(), Some(pc)));
            }
            if kind.includes(FindKind::Call)
                && let Some(call) = self.call(inst)
            {
                let name = call.qualified();
                if contains(&name, needle) {
                    hits.push(self.hit("call", name, Some(pc)));
                }
            }
            if kind.includes(FindKind::Property)
                && matches!(op, Op::PropGet | Op::PropSet)
                && let Some(name) = inst.arguments.first().and_then(|&arg| self.ident(arg))
                && contains(name, needle)
            {
                hits.push(self.hit("property", name, Some(pc)).with_detail(op.name()));
            }
            for (index, &value) in inst
                .arguments
                .iter()
                .chain(&inst.variadic_arguments)
                .enumerate()
            {
                if matches!(op, Op::Jmp | Op::JmpT | Op::JmpF) && index + 1 == inst.arguments.len()
                {
                    continue;
                }
                if kind.includes(FindKind::Property)
                    && !self.object.auto.is_empty()
                    && let Some(name) = self.ident(value).map(str::to_ascii_lowercase)
                    && !self.slots.contains_key(&name)
                    && let Some(property) = self.object.auto.get(&name)
                    && contains(property, needle)
                {
                    hits.push(
                        self.hit("property", *property, Some(pc))
                            .with_detail(format!("Auto storage {name}")),
                    );
                }
                if let Some((tag, value)) = literal(self.file, kind, needle, value) {
                    hits.push(
                        self.hit(tag, value, Some(pc))
                            .with_detail(format!("{} operand {index}", op.name())),
                    );
                }
            }
        }
    }
}

fn literal(
    file: &PexFile,
    kind: FindKind,
    needle: &str,
    operand: Value,
) -> Option<(&'static str, String)> {
    if !kind.includes(FindKind::Constant) && kind != FindKind::String {
        return None;
    }
    if let Value::String(id) = operand {
        let value = text(file, id);
        return contains(value, needle).then(|| ("string", value.to_owned()));
    }
    if kind == FindKind::String {
        return None;
    }
    let value = match operand {
        Value::Identifier(_) | Value::String(_) => return None,
        Value::Integer(i) => {
            if let Some(hex) = needle
                .strip_prefix("0x")
                .or_else(|| needle.strip_prefix("0X"))
            {
                return (u32::from_str_radix(hex, 16).ok()? == i.cast_unsigned())
                    .then(|| ("constant", i.to_string()));
            }
            i.to_string()
        },
        Value::Float(f) => f.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::None => "None".to_owned(),
    };
    contains(&value, needle).then_some(("constant", value))
}
