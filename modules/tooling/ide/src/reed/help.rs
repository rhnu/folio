//! Token-local Reed help. Ordinary identifiers keep their semantic declaration hover.
use folio_hir::SourceLanguage;
use folio_reed::{SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken};
use folio_source::{FileId, SourceSpan};

use super::token_range;
use crate::{Hover, LanguageHelp, language_help::literal_value};

mod catalog;

pub(crate) fn completion(word: &str) -> Option<String> {
    let entry = match word {
        "rev" => catalog::reverse(),
        "get" | "set" => catalog::accessor(word)?,
        "hidden" | "editor" | "unmangled" => catalog::annotation(word)?,

        _ => catalog::word(word)?,
    };
    Some(entry.description.into())
}

pub(crate) const MEMBER_KEYWORDS: &[&str] = &["enum", "flags", "form"];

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
            || (token.text() == "_" && parent.kind() == K::MatchPattern))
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
        ("as", K::ImportDecl) => Some(catalog::alias()),
        ("rev", K::MemberExpr) if super::loop_source(parent) => Some(catalog::reverse()),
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
