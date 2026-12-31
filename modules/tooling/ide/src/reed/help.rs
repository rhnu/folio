//! Token-local Reed help. Ordinary identifiers keep their semantic declaration hover.
use folio_hir::SourceLanguage;
use folio_reed::{SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken};
use folio_source::{FileId, SourceSpan, TextRange};

use super::token_range;
use crate::{Hover, LanguageHelp, language_help::literal_value};

mod catalog;

pub(crate) fn completion(word: &str) -> Option<String> {
    let entry = match word {
        "Reversed" => catalog::reverse(),
        "get" | "set" => catalog::accessor(word)?,
        "conditional" | "hidden" | "editor" | "unmangled" => catalog::annotation(word)?,

        _ => catalog::word(word)?,
    };
    Some(entry.description.into())
}

const MEMBER_KEYWORDS: &[&str] = &["enum", "flags", "form"];

pub(crate) fn event_contract() -> &'static str { catalog::event_contract().description }

/// An unfinished declaration may have no AST member. Check the surrounding
/// modifier list on both sides, excluding the token being replaced.
fn modifiers(
    token: Option<SyntaxToken>,
    step: fn(&SyntaxToken) -> Option<SyntaxToken>,
) -> impl Iterator<Item = SyntaxToken> {
    std::iter::successors(token, step)
        .filter(|token| {
            !token.kind().is_trivia() && token.parent().is_none_or(|p| p.kind() != K::Annotation)
        })
        .take_while(|token| folio_reed::is_modifier(token.text()))
}

pub(crate) fn keywords(
    root: &SyntaxNode,
    edit: TextRange,
    module: bool,
    skse: bool,
) -> impl Iterator<Item = &'static str> {
    // At the file boundaries Rowan only returns the token inside the edit.
    let before = edit
        .start
        .try_into()
        .ok()
        .filter(|&offset| offset > root.text_range().start())
        .and_then(|offset| root.token_at_offset(offset).left_biased());
    let after = edit
        .end
        .try_into()
        .ok()
        .filter(|&offset| offset < root.text_range().end())
        .and_then(|offset| root.token_at_offset(offset).right_biased());
    let mut access = false;
    let mut native = false;
    for token in
        modifiers(before, SyntaxToken::prev_token).chain(modifiers(after, SyntaxToken::next_token))
    {
        match token.text() {
            "pub" | "private" | "export" => access = true,
            "native" => native = true,
            _ => {},
        }
    }
    folio_reed::KEYWORDS
        .iter()
        .chain(MEMBER_KEYWORDS)
        .copied()
        .filter(move |&word| match word {
            "event" => !module || skse,
            "native" => !module && !access && !native,
            "pub" | "private" => !native && !access,
            "export" => !module && !native && !access,
            _ => true,
        })
}

fn discarded_parameter(node: &SyntaxNode) -> bool {
    node.kind() == K::Parameter
        && node
            .ancestors()
            .nth(2)
            .is_some_and(|n| n.kind() == K::EventDecl)
}

/// A declaration name can itself be a contextual word, as in form form or set(get).
fn introducer(token: &SyntaxToken, parent: &SyntaxNode) -> bool {
    let words: &[&str] = match parent.kind() {
        K::Accessor => &["get", "set"],
        K::FormDecl | K::EnumDecl => MEMBER_KEYWORDS,
        _ => return false,
    };
    words.contains(&token.text())
        && parent
            .children_with_tokens()
            .filter_map(SyntaxElement::into_token)
            .find(|t| words.contains(&t.text()))
            .is_some_and(|name| name == *token)
}

pub(super) fn keyword(token: &SyntaxToken, parent: &SyntaxNode) -> bool {
    parent.kind() != K::Annotation
        && !matches!(token.text(), "none" | "true" | "false")
        && (folio_reed::is_keyword(token.text())
            || introducer(token, parent)
            || (token.text() == "_"
                && (parent.kind() == K::MatchPattern || discarded_parameter(parent))))
}

/// A nullable guard, array pattern and plain local all start with let.
fn identifier(token: &SyntaxToken, parent: &SyntaxNode) -> Option<catalog::Entry> {
    let text = token.text();
    match (text, parent.kind()) {
        ("if", K::IfExpr)
            if parent
                .first_child()
                .is_some_and(|n| n.kind() == K::LetCondition) =>
        {
            Some(catalog::conditional_binding())
        },
        ("let", K::LetCondition) => Some(catalog::conditional_binding()),
        ("let", K::LocalStmt)
            if parent
                .first_child()
                .is_some_and(|n| n.kind() == K::ArrayPattern) =>
        {
            Some(catalog::pattern())
        },
        ("as", K::ImportDecl | K::ImportGroup) => Some(catalog::alias()),
        ("event", K::EventDecl) if parent.children_with_tokens().any(|t| t.kind() == K::Equals) => {
            Some(catalog::event_contract())
        },
        ("_", K::Parameter) if discarded_parameter(parent) => Some(catalog::ignored_slot()),
        ("in", K::BinaryExpr) => Some(catalog::membership()),
        ("Reversed", K::MemberExpr) if super::loop_source(parent) => Some(catalog::reverse()),
        ("Int" | "Float" | "Bool" | "String", K::TypeRef) | ("true" | "false" | "none", _) => {
            catalog::word(text)
        },
        ("get" | "set", K::Accessor) if introducer(token, parent) => catalog::accessor(text),
        _ if keyword(token, parent) => catalog::word(text),
        _ => None,
    }
}

pub(super) fn at(token: &SyntaxToken, file: FileId) -> Option<Hover> {
    let parent = token.parent()?;
    let mut range = token_range(token);
    let literal = matches!(token.kind(), K::String | K::Number)
        || (token.kind() == K::Ident && matches!(token.text(), "true" | "false" | "none"));
    let entry = match token.kind() {
        K::At | K::Ident if parent.kind() == K::Annotation => {
            let name = parent
                .children_with_tokens()
                .filter_map(SyntaxElement::into_token)
                .find(|t| t.kind() == K::Ident)?;
            range.start = usize::from(parent.text_range().start());
            range.end = token_range(&name).end;
            catalog::annotation(name.text())?
        },
        K::Ident => identifier(token, &parent)?,
        K::String => catalog::word("String")?,
        K::Number => catalog::word(if token.text().contains('.') {
            "Float"
        } else {
            "Int"
        })?,
        K::InterpolationStart
        | K::InterpolationEnd
        | K::InterpolationOpen
        | K::InterpolationClose
        | K::StringChunk => catalog::interpolation(),
        other => catalog::operator(other, parent.kind())?,
    };
    let mut declaration = entry.title.to_owned();
    let mut details = Vec::new();
    if literal {
        // A direct minus is part of the numeric preview. Binary subtraction
        // leaves its right operand's spelling and value intact.
        if token.kind() == K::Number
            && let Some(unary) = parent.parent().filter(|n| n.kind() == K::UnaryExpr)
            && let Some(sign) = unary.first_token().filter(|t| t.kind() == K::Minus)
        {
            range.start = token_range(&sign).start;
        }
        let negative = range.start < token_range(token).start;
        let value = literal_value(token.text(), negative, SourceLanguage::Reed);
        details.push(value.map_or_else(
            || format!("Invalid {} literal. No value is available.", entry.title),
            |value| format!("Value of literal: {value}"),
        ));
    } else if parent.kind() == K::TypeRef && token.kind() == K::Ident {
        for item in parent.children_with_tokens() {
            match item.kind() {
                K::LBracket => declaration.push_str("[]"),
                K::Question => declaration.push('?'),
                _ => {},
            }
        }
    }
    Some(Hover {
        source: SourceLanguage::Reed,
        type_info: None,
        declaration,
        symbol: None,
        documentation: Some(entry.description.into()),
        language: Some(LanguageHelp {
            example: (!literal).then_some(entry.example),
            reference_url: "https://github.com/RhNu/Folio/blob/main/docs/reed.md",
        }),
        details,
        owner_script: None,
        span: Some(SourceSpan { file, range }),
    })
}
