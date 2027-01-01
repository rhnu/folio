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
    Root, ScriptDecl, ImplDecl, ModuleDecl, ImportDecl, ExtensionModifier, ImportGroup, Annotation,
    FunctionDecl, EventDecl, PropertyDecl, Accessor, BindingDecl, StateDecl, EnumDecl, Variant, FormDecl,
    ParameterList, Parameter, TypeRef, Block, LocalStmt, LetCondition, ArrayPattern, AssignStmt,
    ReturnStmt, DeferStmt, GuardStmt, WhileStmt, ForStmt, BreakStmt, ContinueStmt, ExprStmt, TailExpr,
    NameExpr, LiteralExpr, ParenExpr, IfExpr, BlockExpr, UnaryExpr, BinaryExpr,
    CallExpr, Argument, MemberExpr, NewArrayExpr, IndexExpr, CastExpr,
    InterpolatedExpr, ArrayExpr, RangeExpr, MatchExpr, MatchArm, MatchPattern, MatchGuard,
    Error, Missing,
    Whitespace, Comment, UnclosedComment, Ident, Number, String, UnclosedString, Unknown,
    InterpolationStart, InterpolationEnd, InterpolationOpen, InterpolationClose, StringChunk,
    LParen, RParen, LBrace, RBrace, LBracket, SafeBracket, RBracket, Dot, DotDot, DotDotEq, SafeDot, Comma, Colon,
    Semicolon, At, Question, Coalesce, CoalesceEq, NotIn, Arrow, Equals, PlusEq, MinusEq, StarEq,
    SlashEq, PercentEq, PipeEq, AmpEq, EqEq, NotEq, LessEq, GreaterEq, AndAnd, OrOr,
    Plus, Minus, Star, Slash, Percent, Less, Greater, Bang, Pipe, Amp,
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

/// Call syntax whose operand names a declaration instead of computing a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameOperator {
    Callback,
    State,
}

impl NameOperator {
    pub fn from_word(word: &str) -> Option<Self> {
        match word {
            "nameof" => Some(Self::Callback),
            "stateof" => Some(Self::State),
            _ => None,
        }
    }
}

impl Parse {
    pub fn syntax(&self) -> SyntaxNode { SyntaxNode::new_root(self.green.clone()) }

    fn previous_significant(&self, start: usize) -> Option<SyntaxToken> {
        let root = self.syntax();
        let offset = start.try_into().ok()?;
        if offset > root.text_range().end() {
            return None;
        }
        let mut token = root.token_at_offset(offset).left_biased()?;
        while token.kind().is_trivia() {
            token = token.prev_token()?;
        }
        Some(token)
    }

    /// A slot edit may be inside a qualified constant or immediately before
    /// the closing bracket. The following expression is outside the pattern.
    pub fn array_pattern_at(&self, byte: usize) -> Option<SyntaxNode> {
        let offset = byte.try_into().ok()?;
        let root = self.syntax();
        if offset > root.text_range().end() {
            return None;
        }
        let token = root.token_at_offset(offset).right_biased()?;
        let pattern = token
            .parent()?
            .ancestors()
            .find(|n| n.kind() == SyntaxKind::ArrayPattern)?;
        let range = pattern.text_range();
        (range.start() < offset && (offset < range.end() || token.kind() != SyntaxKind::RBracket))
            .then_some(pattern)
    }

    /// Resolve the owner spelling at an import member edit, including an empty
    /// group or a trailing comma where no member has been parsed yet.
    pub fn import_owner(&self, start: usize) -> Option<SyntaxToken> {
        use SyntaxKind as K;
        let separator = self.previous_significant(start)?;
        let parent = separator.parent()?;
        let import = match (separator.kind(), parent.kind()) {
            (K::Dot, K::ImportDecl) => parent,
            (K::LBrace | K::Comma, K::ImportGroup) => parent.parent()?,
            _ => return None,
        };
        import
            .children_with_tokens()
            .filter_map(SyntaxElement::into_token)
            .find(|token| token.kind() == K::Ident && token.text() != "import")
    }

    /// A leading argument dot has no receiver, including at an unfinished name.
    pub fn shorthand_dot(&self, start: usize) -> Option<SyntaxToken> {
        let dot = self.previous_significant(start)?;
        (dot.kind() == SyntaxKind::Dot && dot.parent()?.kind() == SyntaxKind::Argument)
            .then_some(dot)
    }

    /// Identify the argument being completed even when the name is still empty.
    pub fn name_argument(&self, start: usize) -> Option<(NameOperator, Option<SyntaxToken>)> {
        let open = self.previous_significant(start)?;
        let (call, qualifier) = match open.kind() {
            SyntaxKind::LParen => (open.parent()?, None),
            SyntaxKind::Dot => {
                let member = open
                    .parent()
                    .filter(|node| node.kind() == SyntaxKind::MemberExpr)?;
                let owner = member
                    .first_child()
                    .filter(|node| node.kind() == SyntaxKind::NameExpr)?;
                let argument = member
                    .parent()
                    .filter(|node| node.kind() == SyntaxKind::Argument)?;
                (argument.parent()?, Some(owner.first_token()?))
            },
            _ => return None,
        };
        if call.kind() != SyntaxKind::CallExpr {
            return None;
        }
        let name = call
            .first_child()
            .filter(|node| node.kind() == SyntaxKind::NameExpr)?;
        Some((
            NameOperator::from_word(name.first_token()?.text())?,
            qualifier,
        ))
    }
}
