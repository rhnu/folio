//! Limited type families for embedded helpers. Only the first parameter selects
//! a concrete signature. Ordinary project declarations keep exact Reed types.
use super::{Entry, SourceSpan, Type, World, ast, base, folded_spelling, nullable};

#[derive(Clone, Copy)]
pub(super) enum Family {
    Number,
    Array,
    ObjectArray,
}

/// Retain these names for navigation and signatures in the virtual source.
/// The body checker only receives concrete types for these functions.
pub(super) fn placeholder(owner: &str, node: &ast::TypeRef) -> Option<Type> {
    let name = &node.name.text;
    match (owner, name.as_str()) {
        ("Numbers", "Number") | ("Arrays", "Element" | "ObjectElement") => {},
        _ => return None,
    }
    let mut ty = Type::Script(name.clone());
    if node.array {
        ty = Type::Array(Box::new(ty));
    }
    Some(if node.nullable { nullable(ty) } else { ty })
}

#[derive(Clone)]
pub(super) struct Instance {
    pub definition: SourceSpan,
    pub parameter: Type,
    pub result: Type,
}

impl Family {
    pub(super) fn embedded(owner: &str, first: &Type) -> Option<Self> {
        match (owner, base(first)) {
            ("Numbers", Type::Script(name)) if name == "Number" => Some(Self::Number),
            ("Arrays", Type::Array(item)) => match item.as_ref() {
                Type::Script(name) if name == "Element" => Some(Self::Array),
                Type::Script(name) if name == "ObjectElement" => Some(Self::ObjectArray),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn expected(self) -> &'static str {
        match self {
            Self::Number => "an Int or Float",
            Self::Array => "a typed array",
            Self::ObjectArray => "an array of objects",
        }
    }

    pub(super) fn signature(self, first: &Type, result: &Type) -> Option<(Type, Type)> {
        match (self, base(first)) {
            (Self::Number, Type::Int | Type::Float) => Some((first.clone(), first.clone())),
            (Self::Array | Self::ObjectArray, Type::Array(item)) => {
                if matches!(self, Self::ObjectArray) && !matches!(**item, Type::Script(_)) {
                    return None;
                }
                let result = if matches!(result, Type::Nullable(_)) {
                    nullable(*item.clone())
                } else {
                    result.clone()
                };
                Some((nullable(base(first).clone()), result))
            },
            _ => None,
        }
    }
}

impl Instance {
    /// A script and an enum can share a spelling. Preserve nominal identity
    /// when allocating the module helper in a consuming PEX.
    pub(super) fn runtime(&self, original: &str) -> String {
        let ty = match base(&self.parameter) {
            Type::Array(item) => item.as_ref(),
            other => other,
        };
        let suffix = match ty {
            Type::Enum { owner, name, .. } => format!("{owner}.{name}"),
            Type::Script(name) => format!("@{name}"),
            _ => super::display(ty),
        };
        format!("{original}_{}", folded_spelling(&suffix))
    }
}

impl World {
    pub(super) fn template(&self, definition: Option<SourceSpan>) -> Option<Family> {
        self.reed.templates.get(&definition?).copied()
    }

    pub(super) fn for_receiver(&self, mut entry: Entry, receiver: &Type) -> Option<Entry> {
        if let Some(family) = self.template(entry.info.definition) {
            let (parameter, result) = family.signature(receiver, &entry.info.ty)?;
            entry.info.ty = result;
            for (_, ty, _) in &mut entry.info.parameters {
                ty.clone_from(&parameter);
            }
        }
        Some(entry)
    }
}
