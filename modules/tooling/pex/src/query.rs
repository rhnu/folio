//! Located queries over the decoded prefix of a PEX. Selection uses physical
//! identities, so two states or objects with the same name never share offsets.
use std::{
    collections::{HashMap, HashSet},
    sync::OnceLock,
};

use folio_format_pex::{
    PexFile, PexFunction, PexInspection, PexInstruction, PexMemberId, PexMemberKind, PexObject,
    PexOpcode as Op, PexStringId, PexValue as Value,
};
use serde::Serialize;

mod check;
mod deps;
mod find;
mod refs;

pub use deps::{Candidate, DependencyIndex};
pub use find::FindKind;
pub use refs::{RefFilter, RefKind};

/// A result and its provenance. Missing locations describe declarations,
/// table entries or unknown positions, never instruction zero by convention.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Hit {
    pub kind: &'static str,
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instruction: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_evidence: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub form_id: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub form_evidence: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_instruction: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl Hit {
    fn named(kind: &'static str, value: impl Into<String>) -> Self {
        Self {
            kind,
            value: value.into(),
            ..Self::default()
        }
    }

    fn in_object(mut self, object: &str) -> Self {
        self.object = Some(object.to_owned());
        self
    }

    fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

pub struct Query<'a> {
    inspection: &'a PexInspection,
    selected: Option<HashSet<PexMemberId>>,
    objects: HashMap<usize, Object<'a>>,
}

struct Object<'a> {
    body: &'a PexObject,
    name: &'a str,
    parent: &'a str,
    fields: HashMap<String, &'a str>,
    auto: HashMap<String, &'a str>,
    members: OnceLock<deps::ObjectMembers>,
}

struct Frame<'a> {
    file: &'a PexFile,
    object: &'a Object<'a>,
    function: &'a PexFunction,
    state: Option<&'a str>,
    name: String,
    slots: HashMap<String, &'a str>,
    offsets: &'a [usize],
}

impl<'a> Query<'a> {
    /// Keep object-level declarations, including objects that have no bodies.
    #[must_use]
    pub fn object(mut self, name: &str) -> Self {
        self.objects
            .retain(|_, obj| obj.name.eq_ignore_ascii_case(name));
        self
    }

    /// Pass no selection for the complete file. An explicit empty selection
    /// returns no results, including object and string-table declarations.
    pub fn new(inspection: &'a PexInspection, members: Option<&[PexMemberId]>) -> Self {
        let file = &inspection.file;
        let selected = members.map(|items| {
            items
                .iter()
                .copied()
                .filter(|id| file.function(*id).is_some())
                .collect::<HashSet<_>>()
        });
        let visible = selected
            .as_ref()
            .map(|items| items.iter().map(|id| id.object).collect::<HashSet<_>>());
        let mut objects = HashMap::new();
        for (index, body) in file.objects.iter().enumerate() {
            if visible.as_ref().is_some_and(|set| !set.contains(&index)) {
                continue;
            }
            let fields = body
                .variables
                .iter()
                .map(|field| {
                    (
                        text(file, field.name).to_ascii_lowercase(),
                        text(file, field.type_name),
                    )
                })
                .collect();
            let auto = body
                .properties
                .iter()
                .filter_map(|property| {
                    Some((
                        text(file, property.auto_var?).to_ascii_lowercase(),
                        text(file, property.name),
                    ))
                })
                .collect();
            objects.insert(
                index,
                Object {
                    body,
                    fields,
                    auto,
                    members: OnceLock::new(),
                    name: text(file, body.name),
                    parent: text(file, body.parent_class_name),
                },
            );
        }
        Self {
            inspection,
            selected,
            objects,
        }
    }

    fn objects(&self) -> impl Iterator<Item = (usize, &Object<'_>)> {
        (0..self.inspection.file.objects.len()).filter_map(|i| Some((i, self.objects.get(&i)?)))
    }

    fn frames(&self) -> impl Iterator<Item = Frame<'_>> {
        let file = &self.inspection.file;
        file.member_ids().enumerate().filter_map(|(ordinal, id)| {
            if self.selected.as_ref().is_some_and(|ids| !ids.contains(&id)) {
                return None;
            }
            let object = self.objects.get(&id.object)?;
            let function = file.function(id)?;
            let (state, name) = match id.kind {
                PexMemberKind::State { state, .. } => (
                    Some(text(file, object.body.states[state].name)),
                    text(file, function.name).to_owned(),
                ),
                PexMemberKind::Getter { property } => (
                    None,
                    format!("{}.Get", text(file, object.body.properties[property].name)),
                ),
                PexMemberKind::Setter { property } => (
                    None,
                    format!("{}.Set", text(file, object.body.properties[property].name)),
                ),
            };
            let slots = function
                .parameters
                .iter()
                .map(|slot| (slot.name, slot.type_name))
                .chain(
                    function
                        .locals
                        .iter()
                        .map(|slot| (slot.name, slot.type_name)),
                )
                .map(|(name, ty)| (text(file, name).to_ascii_lowercase(), text(file, ty)))
                .collect();
            Some(Frame {
                file,
                object,
                function,
                state,
                name,
                slots,
                offsets: self
                    .inspection
                    .instruction_offsets
                    .get(ordinal)
                    .map_or(&[], Vec::as_slice),
            })
        })
    }
}

impl<'a> Frame<'a> {
    fn hit(&self, kind: &'static str, value: impl Into<String>, pc: Option<usize>) -> Hit {
        Hit {
            state: self.state.map(str::to_owned),
            member: Some(self.name.clone()),
            instruction: pc,
            offset: pc.and_then(|i| self.offsets.get(i).copied()),
            ..Hit::named(kind, value).in_object(self.object.name)
        }
    }

    fn ident(&self, operand: Value) -> Option<&'a str> {
        let Value::Identifier(id) = operand else {
            return None;
        };
        self.file.resolve_string(id)
    }

    fn ty(&self, operand: Value) -> Option<&'a str> {
        Some(match operand {
            Value::None => "None",
            Value::Bool(_) => "Bool",
            Value::Integer(_) => "Int",
            Value::Float(_) => "Float",
            Value::String(_) => "String",
            Value::Identifier(_) => {
                let key = self.ident(operand)?.to_ascii_lowercase();
                if key == "self" {
                    self.object.name
                } else {
                    self.slots
                        .get(&key)
                        .or_else(|| self.object.fields.get(&key))
                        .copied()?
                }
            },
        })
    }

    fn call(&self, instruction: &PexInstruction) -> Option<Call<'a>> {
        let args = &instruction.arguments;
        let (owner, name) = match instruction.opcode {
            Op::CallStatic => (self.ident(*args.first()?), self.ident(*args.get(1)?)?),
            Op::CallParent => (
                (!self.object.parent.is_empty()).then_some(self.object.parent),
                self.ident(*args.first()?)?,
            ),
            Op::CallMethod => (self.ty(*args.get(1)?), self.ident(*args.first()?)?),
            _ => return None,
        };
        Some(Call { owner, name })
    }
}

struct Call<'a> {
    owner: Option<&'a str>,
    name: &'a str,
}

impl Call<'_> {
    fn qualified(&self) -> String {
        self.owner.map_or_else(
            || self.name.to_owned(),
            |owner| format!("{owner}.{}", self.name),
        )
    }
}

fn text(file: &PexFile, id: PexStringId) -> &str {
    file.resolve_string(id).unwrap_or("<unresolved>")
}

fn contains(value: &str, query: &str) -> bool {
    query.is_empty() || value.to_lowercase().contains(&query.to_lowercase())
}

/// Papyrus array search writes operand 1. Property and method metadata are
/// identifiers too, but they are not variable reads or writes.
fn destination(op: Op) -> Option<usize> {
    match op {
        Op::Nop
        | Op::Return
        | Op::Jmp
        | Op::JmpT
        | Op::JmpF
        | Op::PropSet
        | Op::ArraySetElement => None,
        Op::CallParent | Op::ArrayFindElement | Op::ArrayRFindElement => Some(1),
        Op::CallMethod | Op::CallStatic | Op::PropGet => Some(2),
        _ => Some(0),
    }
}

#[cfg(test)]
mod tests;
