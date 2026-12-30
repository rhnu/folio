//! Offline, dialect-specific help for source language tokens and literal values.
use folio_hir::SourceLanguage;
use folio_papyrus::{PapyrusDialect, SyntaxKind, SyntaxNode, SyntaxToken};
use folio_profiles::{ConstantValue, FlagScope, StandardFlag};
use folio_source::TextRange;

use crate::Hover;

mod catalog;

/// Trusted language examples and reference URLs, separate from user-authored prose.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LanguageHelp {
    pub example: Option<&'static str>,
    pub reference_url: &'static str,
}

pub(crate) fn token_at(root: &SyntaxNode, byte: usize) -> Option<SyntaxToken> {
    if byte >= usize::from(root.text_range().end()) {
        return None;
    }
    let token = root.token_at_offset(byte.try_into().ok()?).right_biased()?;
    let range = crate::symbols::token_range(&token);
    (range.start <= byte && byte < range.end).then_some(token)
}

/// Completion uses the same dialect-specific prose as token hover.
pub(crate) fn completion(word: &str, dialect: PapyrusDialect) -> Option<String> {
    let word = if word == "Auto State" {
        "state".into()
    } else {
        word.to_ascii_lowercase()
    };
    match dialect {
        PapyrusDialect::Skyrim => {
            catalog::skyrim(&word, SyntaxKind::Root).map(|entry| entry.description.into())
        },
    }
}

pub(crate) fn at(token: &SyntaxToken, dialect: PapyrusDialect) -> Option<(Hover, TextRange)> {
    let parent = token.parent()?;
    let word = token.text().to_ascii_lowercase();
    let literal = match token.kind() {
        SyntaxKind::String => Some("string"),
        SyntaxKind::Number if word.starts_with("0x") || !word.contains('.') => Some("int"),
        SyntaxKind::Number => Some("float"),
        SyntaxKind::Ident if parent.kind() == SyntaxKind::LiteralExpr => match word.as_str() {
            "true" | "false" => Some("bool"),
            "none" => Some("none"),
            _ => None,
        },
        _ => None,
    };
    let entry = match dialect {
        PapyrusDialect::Skyrim => {
            if let Some(ty) = literal {
                catalog::skyrim(ty, parent.kind())?
            } else if token.kind() == SyntaxKind::Ident {
                // Flags are not reserved identifiers. Only explain their declaration use.
                if !dialect.is_keyword(&word)
                    && !standard_flag(token, dialect.standard_flag(&word)?)
                {
                    return None;
                }
                if matches!(word.as_str(), "self" | "parent")
                    && parent.kind() != SyntaxKind::NameExpr
                {
                    return None;
                }
                catalog::skyrim(&word, parent.kind())?
            } else {
                catalog::operator(token.kind(), parent.kind() == SyntaxKind::UnaryExpr)?
            }
        },
    };
    let mut range = crate::symbols::token_range(token);
    let mut declaration = entry.title.to_owned();
    let mut details = Vec::new();
    let mut literal_valid = None;
    if literal.is_some() {
        let sign = if token.kind() == SyntaxKind::Number {
            negative_literal(&parent)
        } else {
            None
        };
        let negative = sign.is_some();
        if let Some(sign) = sign {
            range.start = sign.start;
        }
        let value = literal_value(token.text(), negative, SourceLanguage::Papyrus(dialect));
        literal_valid = Some(value.is_some());
        details.push(value.map_or_else(
            || format!("Invalid {} literal; no value is available.", entry.title),
            |value| format!("Value of literal: {value}"),
        ));
    } else if parent.kind() == SyntaxKind::TypeRef {
        // A built-in array type still documents its element type, while keeping [] visible.
        if parent
            .children_with_tokens()
            .filter_map(folio_papyrus::SyntaxElement::into_token)
            .any(|item| item.kind() == SyntaxKind::LBracket)
            && token.kind() == SyntaxKind::Ident
        {
            declaration.push_str("[]");
            details.push("One-dimensional array; its default reference is None.".into());
        }
    }
    tracing::debug!(
        ?dialect,
        start = range.start,
        end = range.end,
        literal = literal.is_some(),
        ?literal_valid,
        "resolved language hover"
    );
    Some((
        Hover {
            source: SourceLanguage::Papyrus(dialect),
            type_info: None,
            symbol: None,
            declaration,
            documentation: Some(entry.description.into()),
            language: Some(LanguageHelp {
                example: if literal.is_some() {
                    None
                } else {
                    entry.example
                },
                reference_url: entry.reference_url,
            }),
            details,
            span: None,
            owner_script: None,
        },
        range,
    ))
}

/// Preview decoded source values without evaluating arbitrary expressions.
pub(crate) fn literal_value(text: &str, negative: bool, source: SourceLanguage) -> Option<String> {
    let signed;
    let spelling = if negative {
        signed = format!("-{text}");
        &signed
    } else {
        text
    };
    Some(match ConstantValue::decode(spelling)? {
        // Keep decoded control characters visible without turning them into layout.
        ConstantValue::String(value) => format!("\"{}\"", value.escape_debug()),
        ConstantValue::Int(value) => value.to_string(),
        ConstantValue::FloatBits(bits) => f32::from_bits(bits).to_string(),
        ConstantValue::Bool(value) if source == SourceLanguage::Reed => value.to_string(),
        ConstantValue::Bool(value) => if value { "True" } else { "False" }.into(),
        ConstantValue::None if source == SourceLanguage::Reed => "none".into(),
        ConstantValue::None => "None".into(),
    })
}

/// Only a direct unary minus belongs to a number; subtraction and ! do not.
fn negative_literal(literal: &SyntaxNode) -> Option<TextRange> {
    let parent = literal.parent()?;
    if parent.kind() != SyntaxKind::UnaryExpr {
        return None;
    }
    let sign = parent
        .children_with_tokens()
        .filter_map(folio_papyrus::SyntaxElement::into_token)
        .find(|token| !token.kind().is_trivia())?;
    (sign.kind() == SyntaxKind::Minus).then(|| crate::symbols::token_range(&sign))
}

/// The parser keeps flag words as Ident tokens, just like declaration names.
pub(crate) fn standard_flag(token: &SyntaxToken, flag: &StandardFlag) -> bool {
    let Some(parent) = token.parent() else {
        return false;
    };
    let kind = parent.kind();
    let scope = match kind {
        SyntaxKind::ScriptDecl => FlagScope::Script,
        SyntaxKind::PropertyDecl => FlagScope::Property,
        SyntaxKind::VariableDecl
            if parent
                .parent()
                .is_some_and(|node| node.kind() == SyntaxKind::Root) =>
        {
            FlagScope::Variable
        },
        _ => return false,
    };
    let words = parent
        .children_with_tokens()
        .filter_map(folio_papyrus::SyntaxElement::into_token)
        .take_while(|item| item.kind() != SyntaxKind::Newline)
        .filter(|item| item.kind() == SyntaxKind::Ident)
        .collect::<Vec<_>>();
    let skip = match kind {
        SyntaxKind::ScriptDecl
            if words
                .get(2)
                .is_some_and(|item| item.text().eq_ignore_ascii_case("extends")) =>
        {
            4
        },
        SyntaxKind::ScriptDecl | SyntaxKind::PropertyDecl => 2,
        SyntaxKind::VariableDecl => 1,
        _ => return false,
    };
    let flags = words.get(skip..).unwrap_or_default();
    let auto = flags
        .iter()
        .any(|item| item.text().eq_ignore_ascii_case("Auto"));
    flags.contains(token) && scope.accepts(flag.scopes, auto)
}

#[cfg(test)]
mod tests;
