//! Owned, source mapped semantic input and typed facts shared by analysis clients.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
};

use folio_profiles::PapyrusDialect;
pub use folio_profiles::{Constant, ConstantValue, MemberNamespace, SourceLanguage};
use folio_source::{FileId, SourceSpan};

/// A script's main declaration or a compile-time module, scoped to one view.
/// Implementations refer to this owner but never allocate a new script.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OwnerId {
    pub file: FileId,
    pub ordinal: usize,
}

impl OwnerId {
    pub const fn papyrus(file: FileId) -> Self { Self { file, ordinal: 0 } }
}

/// Lookup key for a signature and its optional body, independent of the file of use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DefId {
    pub owner: OwnerId,
    pub member: MemberId,
}

/// A name and its original source range, before name binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameRef {
    pub text: String,
    pub span: SourceSpan,
}

/// Semantic type facts; `Error` prevents one failed lookup from cascading.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    Void,
    /// A diverging expression has no successor (e.g. a block ending in return).
    Never,
    /// Nullable references are distinct until presence has been proven.
    Nullable(Box<Self>),
    Int,
    /// Reed-only nominal type, represented by an Int at the Skyrim boundary.
    Enum {
        owner: String,
        name: String,
        flags: bool,
    },
    Float,
    Bool,
    String,
    Script(String),
    Array(Box<Self>),
    None,
    Error,
}

impl Type {
    /// Keep the lexical type of malformed strings and overflowing numbers for
    /// recovery. The target reports an unrepresentable value at its own span.
    pub fn of_literal(literal: &Constant) -> Self {
        match literal.value() {
            Some(ConstantValue::Bool(_)) => Self::Bool,
            Some(ConstantValue::Int(_)) => Self::Int,
            Some(ConstantValue::FloatBits(_)) => Self::Float,
            Some(ConstantValue::String(_)) => Self::String,
            Some(ConstantValue::None) => Self::None,
            None => {
                let text = literal.spelling().trim();
                if text.starts_with('"') {
                    Self::String
                } else if text.contains('.') {
                    Self::Float
                } else {
                    Self::Int
                }
            },
        }
    }

    /// Validate the declaration shape before constructing a semantic type.
    pub fn from_spelling(text: &str, dialect: PapyrusDialect) -> Self {
        let Some((name, array)) = dialect.type_shape(text.trim()) else {
            return Self::Error;
        };
        let element = match name.to_ascii_lowercase().as_str() {
            "int" => Self::Int,
            "float" => Self::Float,
            "bool" => Self::Bool,
            "string" => Self::String,
            _ => Self::Script(name.to_owned()),
        };
        if array {
            Self::Array(Box::new(element))
        } else {
            element
        }
    }

    /// Compares Papyrus type identities while preserving their original spelling.
    pub fn same_type(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Script(left), Self::Script(right)) => left.eq_ignore_ascii_case(right),
            (Self::Array(left), Self::Array(right))
            | (Self::Nullable(left), Self::Nullable(right)) => left.same_type(right),
            _ => self == other,
        }
    }
}

/// Stable semantic identity within one analysis view.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Symbol {
    Script(String),
    /// The current instance, distinct from a type qualifier even when an
    /// import alias has the same spelling as a Papyrus keyword.
    SelfReceiver {
        script: String,
    },
    /// Restricted ancestor-call context, never an ordinary script value.
    ParentReceiver {
        script: String,
    },
    /// Compiler-provided operations independent of CK or SDK declarations.
    Intrinsic {
        name: String,
    },
    Member {
        namespace: MemberNamespace,
        script: String,
        name: String,
    },
    /// Compile-time names keep their exact spelling and never occupy PEX slots.
    Enum {
        script: String,
        name: String,
    },
    Variant {
        script: String,
        enumeration: String,
        name: String,
    },
    Form {
        script: String,
        name: String,
    },
    /// A module-level SKSE callback contract. Only its string key reaches PEX.
    ModEvent {
        script: String,
        name: String,
    },
    /// A named dispatch state, independent of the methods implemented in it.
    State {
        script: String,
        name: String,
    },
    StateMember {
        script: String,
        state: String,
        name: String,
    },
    PropertyAccessor {
        script: String,
        property: String,
        name: String,
    },
    Parameter {
        owner: Box<Self>,
        name: String,
    },
    Local {
        owner: Box<Self>,
        name: String,
        /// Declaration byte offset distinguishes equally named sibling-block locals.
        identity: usize,
    },
}

/// A case-insensitive semantic key. Local declaration offsets remain part of identity.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct SymbolKey(Symbol);

impl SymbolKey {
    pub fn new(symbol: &Symbol) -> Self {
        fn normalize(symbol: &mut Symbol) {
            match symbol {
                Symbol::Enum { .. }
                | Symbol::Variant { .. }
                | Symbol::Form { .. }
                | Symbol::ModEvent { .. } => {},
                Symbol::SelfReceiver { script } => {
                    *symbol = Symbol::Script(script.to_ascii_lowercase());
                },
                Symbol::Script(name)
                | Symbol::ParentReceiver { script: name }
                | Symbol::Intrinsic { name } => name.make_ascii_lowercase(),
                Symbol::Member { script, name, .. } | Symbol::State { script, name } => {
                    script.make_ascii_lowercase();
                    name.make_ascii_lowercase();
                },
                Symbol::StateMember {
                    script,
                    state,
                    name,
                } => {
                    script.make_ascii_lowercase();
                    state.make_ascii_lowercase();
                    name.make_ascii_lowercase();
                },
                Symbol::PropertyAccessor {
                    script,
                    property,
                    name,
                } => {
                    script.make_ascii_lowercase();
                    property.make_ascii_lowercase();
                    name.make_ascii_lowercase();
                },
                Symbol::Parameter { owner, name } | Symbol::Local { owner, name, .. } => {
                    normalize(owner);
                    name.make_ascii_lowercase();
                },
            }
        }
        let mut symbol = symbol.clone();
        normalize(&mut symbol);
        Self(symbol)
    }
}

/// A resolved use, including the original spelling and its defining location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub name: NameRef,
    pub symbol: Symbol,
    pub definition: Option<SourceSpan>,
}

mod body;
pub use body::*;

/// Source declaration information required for target layout and ABI lowering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemberKind {
    Variable,
    Property {
        auto: bool,
        read_only: bool,
    },
    /// Imported PEX signatures can lack enough information to classify a callable.
    UnknownCallable {
        global: bool,
    },
    Function {
        event: bool,
        global: bool,
        native: bool,
    },
}

impl MemberKind {
    pub const fn namespace(&self) -> MemberNamespace {
        match self {
            Self::Variable => MemberNamespace::Variable,
            Self::Property { .. } => MemberNamespace::Property,
            Self::Function { .. } | Self::UnknownCallable { .. } => MemberNamespace::Callable,
        }
    }
}

/// A missing default and a default lost during PEX extraction have different semantics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParameterDefault {
    Required,
    Literal(Constant),
    Unknown,
}

impl ParameterDefault {
    pub fn literal(&self) -> Option<&str> {
        match self {
            Self::Literal(value) => Some(value.spelling()),
            Self::Required | Self::Unknown => None,
        }
    }
}

/// A named parameter in declaration order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParameterFact {
    pub name: String,
    pub ty: Type,
    pub default: ParameterDefault,
    pub span: SourceSpan,
}

/// One source member, distinct from body and cross-reference facts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberFact {
    pub symbol: Symbol,
    pub kind: MemberKind,
    pub ty: Type,
    pub parameters: Vec<ParameterFact>,
    pub flags: Vec<String>,
    pub initial_literal: Option<Constant>,
    pub span: SourceSpan,
}

/// State declaration, including the runtime startup state marker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateFact {
    pub name: String,
    pub auto: bool,
    pub span: SourceSpan,
}

/// Source declaration with a resolved type and original location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclarationFact {
    pub symbol: Symbol,
    pub ty: Type,
    pub span: SourceSpan,
}

/// Inlining is evaluated after binding, with the actual argument order intact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InlinePolicy {
    Prefer,
    Always,
}

/// Owned partial semantic model. Error facts coexist with valid sibling facts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Script {
    pub language: SourceLanguage,
    pub dialect: PapyrusDialect,
    pub name: Option<NameRef>,
    pub documentation: Option<Arc<str>>,
    /// Only local declarations own documentation. Inherited signatures never copy it.
    pub member_documentation: Arc<HashMap<(SourceSpan, MemberNamespace), String>>,
    pub parent: Option<NameRef>,
    pub flags: Vec<String>,
    /// Source declarations are shared by descendants independently of the body.
    pub members: Arc<Vec<MemberFact>>,
    /// One group per ancestor in nearest-first order. External shapes keep their
    /// child-specific use location for diagnostics.
    pub ancestor_members: Vec<Arc<Vec<MemberFact>>>,
    /// Typed shapes for members reached through other script instances or imports.
    pub referenced_members: Vec<MemberFact>,
    pub states: Vec<StateFact>,
    pub declarations: Vec<DeclarationFact>,
    pub bodies: Vec<Body>,
    pub inline: BTreeMap<MemberId, InlinePolicy>,
    /// Compile-time module definitions materialized for this script only.
    pub module_helpers: BTreeSet<MemberId>,
}

impl Script {
    /// Editing an owned model must leave published ancestors and descendants intact.
    pub fn members_mut(&mut self) -> &mut Vec<MemberFact> { Arc::make_mut(&mut self.members) }

    pub fn inherited_members(&self) -> impl Iterator<Item = &MemberFact> {
        self.ancestor_members.iter().flat_map(|group| group.iter())
    }

    /// Walk the authoritative facts in their owning body without copying subtrees.
    pub fn expressions(&self) -> impl Iterator<Item = (&Body, &ExpressionFact)> {
        self.bodies
            .iter()
            .flat_map(|body| body.nodes.expressions().map(move |expr| (body, expr)))
    }

    /// Finds the innermost typed expression covering a source byte offset.
    pub fn expression_at(&self, file: FileId, offset: usize) -> Option<(&Body, &ExpressionFact)> {
        self.expressions()
            .filter(|(_, fact)| {
                fact.span.file == file
                    && fact.span.range.start <= offset
                    && offset < fact.span.range.end
            })
            .min_by_key(|(_, fact)| fact.span.range.end - fact.span.range.start)
    }
}
