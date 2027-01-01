//! Located syntax. A name's range covers its exact spelling; enclosing ranges
//! include modifiers and punctuation. Offsets belong to the original UTF-8 file.
use folio_source::TextRange;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Name {
    pub text: String,
    pub range: TextRange,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FragmentKind {
    Script,
    Impl,
    Module,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Fragment {
    pub kind: FragmentKind,
    pub name: Name,
    pub parent: Option<Name>,
    pub file_scoped: bool,
    pub modifiers: Modifiers,
    pub imports: Vec<Import>,
    pub members: Vec<Member>,
    pub range: TextRange,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Modifiers {
    pub keywords: Vec<Name>,
    /// The name excludes the leading `@`.
    pub annotations: Vec<Name>,
}

impl Modifiers {
    pub fn has(&self, keyword: &str) -> bool {
        self.keywords.iter().any(|name| name.text == keyword)
    }

    pub fn annotated(&self, annotation: &str) -> bool {
        self.annotations.iter().any(|name| name.text == annotation)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Import {
    /// Expose the named function only through receiver syntax.
    pub extension: bool,
    pub path: Vec<Name>,
    pub alias: Option<Name>,
    /// Grouped imports share the same owner span. Each member's range covers
    /// its own name and optional alias inside the braces.
    pub range: TextRange,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TypeRef {
    pub name: Name,
    pub array: bool,
    pub nullable: bool,
    pub range: TextRange,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Member {
    pub name: Name,
    pub modifiers: Modifiers,
    pub kind: MemberKind,
    pub range: TextRange,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MemberKind {
    Function(Function),
    Event(Function),
    Property(Property),
    Binding(Binding),
    State(Vec<Member>),
    Enum {
        flags: bool,
        base: TypeRef,
        variants: Vec<Variant>,
    },
    Form {
        ty: TypeRef,
        plugin: Expr,
        id: Expr,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Variant {
    pub name: Name,
    pub value: Expr,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BindingKind {
    Let,
    Var,
    Const,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Binding {
    pub kind: BindingKind,
    pub ty: Option<TypeRef>,
    pub initializer: Option<Expr>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Function {
    pub parameters: Vec<Parameter>,
    pub return_type: Option<TypeRef>,
    pub body: Body,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Parameter {
    pub name: Name,
    /// Event implementations can take their parameter types from a known contract.
    pub ty: Option<TypeRef>,
    pub default: Option<Expr>,
    pub range: TextRange,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Body {
    /// Semicolon alone, as in a native declaration or `private set;`.
    Declaration,
    /// An event contract names a runtime event with a string literal after `=`.
    EventName(Expr),
    Expr(Expr),
    Block(Block),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Property {
    pub ty: TypeRef,
    pub initializer: Option<Expr>,
    /// Shorthand expression after `=>`.
    pub computed: Option<Expr>,
    pub accessors: Vec<Accessor>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Accessor {
    /// The `get` or `set` token.
    pub name: Name,
    pub modifiers: Modifiers,
    /// Explicit parameter in `set(value)`. Other forms have no named parameter.
    pub parameter: Option<Name>,
    pub body: Body,
    pub range: TextRange,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Block {
    pub statements: Vec<Stmt>,
    pub tail: Option<Box<Expr>>,
    pub range: TextRange,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub range: TextRange,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StmtKind {
    Local {
        name: Name,
        binding: Binding,
    },
    LetElse {
        bindings: Vec<ConditionClause>,
        otherwise: Block,
    },
    Guard {
        clauses: Vec<ConditionClause>,
        otherwise: Block,
    },
    Assign {
        target: Expr,
        op: String,
        op_range: TextRange,
        value: Expr,
    },
    Return(Option<Expr>),
    Defer(Block),
    While {
        condition: Expr,
        body: Block,
    },
    For {
        binding: ForBinding,
        iterable: Expr,
        body: Block,
    },
    Break,
    Continue,
    Expr(Expr),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ForBinding {
    pub index: Option<Name>,
    pub item: Name,
    /// A conditional element binding skips empty object slots.
    pub skip_none: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Argument {
    /// In `.name` the label and the value share the same identifier.
    pub label: Option<Name>,
    pub value: Expr,
    pub range: TextRange,
}

impl Argument {
    /// The dot selects the parameter, leaving the identifier for the value.
    pub fn label_site(&self) -> Option<(&str, TextRange)> {
        let label = self.label.as_ref()?;
        let range = if label.range == self.value.range {
            TextRange {
                start: self.range.start,
                end: self.range.start + 1,
            }
        } else {
            label.range
        };
        Some((&label.text, range))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub range: TextRange,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArrayPattern {
    pub slots: Vec<ArraySlot>,
    /// Number of leading slots before `..`, or None for an exact length.
    pub rest: Option<usize>,
    pub range: TextRange,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ArraySlot {
    Binding(Name),
    Ignore(TextRange),
    /// A bare identifier binds. Parentheses select an existing value.
    Value(Expr),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Pattern {
    Name { name: Name, ty: Option<TypeRef> },
    Array(ArrayPattern),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConditionClause {
    /// A missing pattern tests the expression as a Bool.
    pub pattern: Option<Pattern>,
    pub value: Expr,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MatchArm {
    /// A standalone wildcard has no tests. Other alternatives retain source order.
    pub patterns: Vec<MatchPattern>,
    /// Runs after the first matching alternative and can see its captures.
    pub guard: Option<Expr>,
    /// An unbraced expression is the tail of a single-expression block.
    pub body: Block,
    pub range: TextRange,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MatchPattern {
    Value(Expr),
    Array(ArrayPattern),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExprKind {
    Error,
    Name(Name),
    /// Raw text, including quotes, numeric prefixes or the keywords true, false and none.
    Literal(String),
    /// Literal chunks have ordinary string spelling after decoding doubled braces.
    /// Each expression keeps its original byte range, excluding the delimiters.
    Interpolated(Vec<Expr>),
    Array(Vec<Expr>),
    Range {
        start: Box<Expr>,
        end: Box<Expr>,
        inclusive: bool,
    },
    Unary {
        op: String,
        operand: Box<Expr>,
    },
    Binary {
        left: Box<Expr>,
        op: String,
        op_range: TextRange,
        right: Box<Expr>,
    },
    Member {
        receiver: Box<Expr>,
        name: Name,
        safe: bool,
    },
    Index {
        receiver: Box<Expr>,
        index: Box<Expr>,
        safe: bool,
    },
    Call {
        callee: Box<Expr>,
        arguments: Vec<Argument>,
    },
    Cast {
        value: Box<Expr>,
        ty: TypeRef,
    },
    NewArray {
        element: TypeRef,
        length: Box<Expr>,
    },
    Block(Block),
    Match {
        subject: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    If {
        condition: Vec<ConditionClause>,
        then_branch: Block,
        else_branch: Option<Box<Expr>>,
    },
}
