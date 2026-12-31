//! Function-local, source-mapped expression and statement storage.
use std::{
    ops::{Index, IndexMut},
    sync::Arc,
};

use folio_source::SourceSpan;

use crate::{Binding, DeclarationFact, NameRef, Symbol, Type};

/// Index into the owning body's expression table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ExprId(usize);

impl ExprId {
    /// Use the same dense index for side tables scoped to the owning body.
    pub const fn index(self) -> usize { self.0 }
}

/// Index into the owning body's statement table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StmtId(usize);

pub type Block = Vec<StmtId>;

/// Each expression occurs once, including a conversion inserted by its parent.
/// Reused bodies share storage until a module copy needs new dispatch names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BodyNodes {
    expressions: Arc<Vec<ExpressionFact>>,
    statements: Arc<Vec<Statement>>,
}

impl BodyNodes {
    pub fn push_expr(&mut self, expression: ExpressionFact) -> ExprId {
        let id = ExprId(self.expressions.len());
        Arc::make_mut(&mut self.expressions).push(expression);
        id
    }

    pub fn push_stmt(&mut self, statement: Statement) -> StmtId {
        let id = StmtId(self.statements.len());
        Arc::make_mut(&mut self.statements).push(statement);
        id
    }

    pub fn expressions(&self) -> impl ExactSizeIterator<Item = &ExpressionFact> {
        self.expressions.iter()
    }

    /// Rebind a copied function without changing its local expression IDs.
    pub fn expressions_mut(&mut self) -> impl ExactSizeIterator<Item = &mut ExpressionFact> {
        Arc::make_mut(&mut self.expressions).iter_mut()
    }

    pub fn statements(&self) -> impl ExactSizeIterator<Item = &Statement> { self.statements.iter() }

    /// Declaration symbols share the same owner as the references in the body.
    pub fn statements_mut(&mut self) -> impl ExactSizeIterator<Item = &mut Statement> {
        Arc::make_mut(&mut self.statements).iter_mut()
    }
}

impl Index<ExprId> for BodyNodes {
    type Output = ExpressionFact;

    fn index(&self, id: ExprId) -> &Self::Output { &self.expressions[id.0] }
}

impl IndexMut<ExprId> for BodyNodes {
    fn index_mut(&mut self, id: ExprId) -> &mut Self::Output {
        &mut Arc::make_mut(&mut self.expressions)[id.0]
    }
}

impl Index<StmtId> for BodyNodes {
    type Output = Statement;

    fn index(&self, id: StmtId) -> &Self::Output { &self.statements[id.0] }
}

/// Position of a callable in the owning script's declarations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MemberId(pub usize);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Body {
    pub member: MemberId,
    pub nodes: BodyNodes,
    pub entry: Block,
}

impl Body {
    pub fn statements(&self) -> impl ExactSizeIterator<Item = &Statement> {
        self.entry.iter().map(|&id| &self[id])
    }
}

impl Index<ExprId> for Body {
    type Output = ExpressionFact;

    fn index(&self, id: ExprId) -> &Self::Output { &self.nodes[id] }
}

impl Index<StmtId> for Body {
    type Output = Statement;

    fn index(&self, id: StmtId) -> &Self::Output { &self.nodes[id] }
}

/// A semantic use. Retain the original type for IDE queries after conversion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpressionFact {
    pub span: SourceSpan,
    pub ty: Type,
    pub binding: Option<Binding>,
    pub conversion: Option<Type>,
    pub kind: ExpressionKind,
}

impl ExpressionFact {
    pub fn result_type(&self) -> &Type { self.conversion.as_ref().unwrap_or(&self.ty) }

    /// A receiver keeps its binding through parentheses. Two expressions of
    /// the same script type need not have access to the same storage.
    pub fn receiver_kind(&self) -> ReceiverKind {
        match self.binding.as_ref().map(|binding| &binding.symbol) {
            Some(Symbol::Script(_)) => ReceiverKind::Script,
            Some(Symbol::SelfReceiver { .. }) => ReceiverKind::SelfRef,
            Some(Symbol::ParentReceiver { .. }) => ReceiverKind::Parent,
            _ => ReceiverKind::Instance,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiverKind {
    Script,
    SelfRef,
    Parent,
    Instance,
}

/// Binding selects the owner and name. The place determines storage and evaluation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Frame,
    Field,
    AutoProperty { read_only: bool },
    Property { receiver: Option<ExprId> },
    Element { array: ExprId, index: ExprId },
}

/// Static dispatch names the defining script. Instance calls keep the evaluated receiver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dispatch {
    Global { script: String },
    Method { receiver: Option<ExprId> },
    Parent,
    ArrayFind { array: ExprId, reverse: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallTarget {
    pub name: String,
    pub dispatch: Dispatch,
    pub parameters: Vec<Type>,
}

/// Preserve source order separately from declaration order, including incomplete calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Argument {
    pub value: ExprId,
    pub label: Option<NameRef>,
    pub parameter: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOperator {
    Positive,
    Negative,
    Not,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOperator {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    And,
    Or,
}

/// Both binary expressions and compound updates retain the exact operator location.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BinaryOperatorToken {
    pub kind: BinaryOperator,
    pub span: SourceSpan,
}

impl BinaryOperator {
    pub const fn at(self, span: SourceSpan) -> BinaryOperatorToken {
        BinaryOperatorToken { kind: self, span }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExpressionKind {
    Missing,
    Block {
        statements: Block,
        tail: Option<ExprId>,
    },
    If {
        condition: ExprId,
        then_branch: ExprId,
        else_if: Vec<(ExprId, ExprId)>,
        else_branch: Option<ExprId>,
    },
    /// An already evaluated reference narrowed by the surrounding guard.
    AssumeSome(ExprId),
    Literal(crate::Constant),
    /// A type, receiver or callable name. Ordinary reads have a resolved place.
    Reference(NameRef),
    Member {
        owner: ExprId,
        name: NameRef,
    },
    Place(Place),
    ArrayLength {
        array: ExprId,
        name: NameRef,
    },
    Unary {
        operator: UnaryOperator,
        operand: ExprId,
    },
    Binary {
        operator: BinaryOperatorToken,
        left: ExprId,
        right: ExprId,
    },
    Cast {
        value: ExprId,
        target: Type,
    },
    NewArray {
        element_type: Type,
        length: ExprId,
    },
    Call {
        callee: ExprId,
        target: Option<CallTarget>,
        arguments: Vec<Argument>,
        parameter_defaults: Vec<Option<(Type, crate::Constant)>>,
    },
    Parenthesized(ExprId),
}

/// Only a successfully checked place may participate in an assignment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Statement {
    Return {
        span: SourceSpan,
        value: Option<ExprId>,
    },
    Variable {
        declaration: DeclarationFact,
        value: Option<ExprId>,
    },
    Assignment {
        span: SourceSpan,
        target: ExprId,
        value: ExprId,
        compound: Option<BinaryOperatorToken>,
    },
    Expression(ExprId),
    /// Run the block when control leaves the current lexical scope.
    Defer(ExprId),
    While {
        span: SourceSpan,
        condition: ExprId,
        body: Block,
    },
    /// Leave the nearest enclosing loop body.
    Break(SourceSpan),
    /// Resume at the nearest enclosing loop's condition.
    Continue(SourceSpan),
    Error(SourceSpan),
}
