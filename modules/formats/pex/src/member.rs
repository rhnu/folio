//! Physical member identity. Names alone need not identify a function or its state.
use super::{PexDebugFunctionType, PexFile, PexFunction};

/// Indices are valid for the source file until its member tables are reordered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PexMemberId {
    pub object: usize,
    pub kind: PexMemberKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PexMemberKind {
    State { state: usize, function: usize },
    Getter { property: usize },
    Setter { property: usize },
}

impl PexMemberKind {
    pub const fn debug_type(self) -> PexDebugFunctionType {
        match self {
            Self::State { .. } => PexDebugFunctionType::Normal,
            Self::Getter { .. } => PexDebugFunctionType::Getter,
            Self::Setter { .. } => PexDebugFunctionType::Setter,
        }
    }
}

impl PexFile {
    /// Drop only the old operand encodings when replacing a function body.
    pub fn clear_member_encoding(&mut self, id: PexMemberId) {
        let ordinal = self.member_ids().position(|other| other == id);
        if let Some(index) = ordinal {
            self.layout.bool_bytes.remove(&(index + 1));
        }
    }

    /// Iterate accessors and state functions in binary order, including native declarations.
    pub fn member_ids(&self) -> impl Iterator<Item = PexMemberId> {
        self.objects
            .iter()
            .enumerate()
            .flat_map(|(object, script)| {
                let properties =
                    script
                        .properties
                        .iter()
                        .enumerate()
                        .flat_map(|(property, item)| {
                            [
                                item.read_function
                                    .as_ref()
                                    .map(|_| PexMemberKind::Getter { property }),
                                item.write_function
                                    .as_ref()
                                    .map(|_| PexMemberKind::Setter { property }),
                            ]
                            .into_iter()
                            .flatten()
                        });
                let functions = script.states.iter().enumerate().flat_map(|(state, item)| {
                    (0..item.functions.len())
                        .map(move |function| PexMemberKind::State { state, function })
                });
                properties
                    .chain(functions)
                    .map(move |kind| PexMemberId { object, kind })
            })
    }

    pub fn function(&self, id: PexMemberId) -> Option<&PexFunction> {
        let object = self.objects.get(id.object)?;
        match id.kind {
            PexMemberKind::State { state, function } => {
                object.states.get(state)?.functions.get(function)
            },
            PexMemberKind::Getter { property } => {
                object.properties.get(property)?.read_function.as_ref()
            },
            PexMemberKind::Setter { property } => {
                object.properties.get(property)?.write_function.as_ref()
            },
        }
    }

    pub fn function_mut(&mut self, id: PexMemberId) -> Option<&mut PexFunction> {
        let object = self.objects.get_mut(id.object)?;
        match id.kind {
            PexMemberKind::State { state, function } => {
                object.states.get_mut(state)?.functions.get_mut(function)
            },
            PexMemberKind::Getter { property } => {
                object.properties.get_mut(property)?.read_function.as_mut()
            },
            PexMemberKind::Setter { property } => {
                object.properties.get_mut(property)?.write_function.as_mut()
            },
        }
    }

    /// A state-qualified function name or a property-qualified accessor name.
    pub fn member_name(&self, id: PexMemberId) -> Option<String> {
        let name = self.resolve_string(self.function(id)?.name)?;
        Some(match id.kind {
            PexMemberKind::State { state, .. } => {
                let state =
                    self.resolve_string(self.objects.get(id.object)?.states.get(state)?.name)?;
                if state.is_empty() {
                    name.to_owned()
                } else {
                    format!("{state}.{name}")
                }
            },
            PexMemberKind::Getter { .. } => format!("{name}.Get"),
            PexMemberKind::Setter { .. } => format!("{name}.Set"),
        })
    }
}
