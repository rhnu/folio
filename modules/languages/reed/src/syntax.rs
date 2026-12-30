use folio_source::TextRange;
use rowan::{GreenNode, Language};

use crate::Fragment;

/// A single list gives the syntax kinds matching dense, checked Rowan IDs.
macro_rules! syntax_kinds {
    ($($kind:ident),* $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        #[repr(u16)]
        pub enum SyntaxKind { $($kind),* }

        const KINDS: &[SyntaxKind] = &[$(SyntaxKind::$kind),*];
    };
}

syntax_kinds! {
    Root, ScriptDecl, ImplDecl, ModuleDecl, ImportDecl, Annotation,
    FunctionDecl, EventDecl, PropertyDecl, Accessor, BindingDecl, StateDecl,
    ParameterList, Parameter, TypeRef, Block, LocalStmt, AssignStmt,
    ReturnStmt, WhileStmt, ForStmt, BreakStmt, ContinueStmt, ExprStmt, TailExpr,
    NameExpr, LiteralExpr, ParenExpr, IfExpr, BlockExpr, UnaryExpr, BinaryExpr,
    CallExpr, Argument, MemberExpr, NewArrayExpr, IndexExpr, CastExpr,
    InterpolatedExpr, ArrayExpr, RangeExpr,
    Error, Missing,
    Whitespace, Comment, UnclosedComment, Ident, Number, String, UnclosedString, Unknown,
    InterpolationStart, InterpolationEnd, InterpolationOpen, InterpolationClose, StringChunk,
    LParen, RParen, LBrace, RBrace, LBracket, RBracket, Dot, DotDot, SafeDot, Comma, Colon,
    Semicolon, At, Question, Coalesce, Arrow, Equals, PlusEq, MinusEq, StarEq,
    SlashEq, PercentEq, EqEq, NotEq, LessEq, GreaterEq, AndAnd, OrOr,
    Plus, Minus, Star, Slash, Percent, Less, Greater, Bang,
}

impl SyntaxKind {
    pub fn is_trivia(self) -> bool {
        matches!(
            self,
            Self::Whitespace | Self::Comment | Self::UnclosedComment
        )
    }

    pub(crate) fn raw(self) -> rowan::SyntaxKind { rowan::SyntaxKind(self as u16) }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ReedLanguage {}

impl Language for ReedLanguage {
    type Kind = SyntaxKind;

    fn kind_from_raw(raw: rowan::SyntaxKind) -> SyntaxKind { KINDS[usize::from(raw.0)] }

    fn kind_to_raw(kind: SyntaxKind) -> rowan::SyntaxKind { kind.raw() }
}

pub type SyntaxNode = rowan::SyntaxNode<ReedLanguage>;
pub type SyntaxToken = rowan::SyntaxToken<ReedLanguage>;
pub type SyntaxElement = rowan::SyntaxElement<ReedLanguage>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyntaxError {
    pub kind: SyntaxErrorKind,
    pub message: String,
    pub range: TextRange,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyntaxErrorKind {
    UnclosedComment,
    UnclosedString,
    Unexpected,
    Missing,
    MixedScopes,
    NestingLimit,
}

/// Immutable tree and the recovered declarations for one physical source file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Parse {
    pub green: GreenNode,
    pub errors: Vec<SyntaxError>,
    pub fragments: Vec<Fragment>,
}

impl Parse {
    pub fn syntax(&self) -> SyntaxNode { SyntaxNode::new_root(self.green.clone()) }
}
