//! Papyrus literal syntax, including source trivia and declaration carriers.

use folio_profiles::{decode_integer_token, decode_string_token};

use crate::{
    Constant, ConstantValue, PapyrusDialect, SyntaxKind, SyntaxNode, lexer::literal_tokens,
};

/// The parser already classified literal expressions. Only unary minus needs
/// a shape check, and trivia between the sign and its number is insignificant.
fn source_literal(node: &SyntaxNode) -> Option<String> {
    let mut tokens = node
        .descendants_with_tokens()
        .filter_map(rowan::NodeOrToken::into_token)
        .filter(|token| !token.kind().is_trivia());
    match node.kind() {
        SyntaxKind::LiteralExpr => {
            let token = tokens.next()?;
            Some(token.text().to_owned())
        },
        SyntaxKind::UnaryExpr if tokens.next()?.kind() == SyntaxKind::Minus => {
            let token = tokens.next()?;
            (token.kind() == SyntaxKind::Number && tokens.next().is_none())
                .then(|| format!("-{}", token.text()))
        },
        _ => None,
    }
}

/// Read an already parsed source expression without running the lexer again.
pub fn constant_from_source(node: &SyntaxNode) -> Constant {
    source_literal(node).map_or_else(
        || Constant::from_normalized(node.text().to_string(), None),
        Constant::from,
    )
}

/// External declarations may contain arbitrary text. Require a complete
/// Papyrus literal, retaining the original spelling for declaration displays.
pub fn constant_from_text(text: &str) -> Constant {
    Constant::from_normalized(
        text.to_owned(),
        normalize_constant_literal_text(text).as_deref(),
    )
}

/// Normalize literal syntax from either source or an external declaration carrier.
/// This validates shape only: type/range/escape validation belongs to the decoders.
/// An interior physical newline needs a backslash to continue the expression.
pub fn normalize_constant_literal_text(text: &str) -> Option<String> {
    let text = text.trim_matches([' ', '\t', '\r', '\n']);
    let mut tokens = literal_tokens(text);
    tokens.retain(|token| !token.kind.is_trivia() || token.ends_line(text));
    match tokens.as_slice() {
        [token]
            if matches!(token.kind, SyntaxKind::Number | SyntaxKind::String)
                || (token.kind == SyntaxKind::Ident
                    && ["true", "false", "none"]
                        .iter()
                        .any(|word| token.text(text).eq_ignore_ascii_case(word))) =>
        {
            Some(token.text(text).to_owned())
        },
        [minus, value] if minus.kind == SyntaxKind::Minus && value.kind == SyntaxKind::Number => {
            Some(format!("-{}", value.text(text)))
        },
        _ => None,
    }
}

/// Declaration constants allow Int-to-Float widening and None reference initialization.
pub fn constant_literal_matches_type(text: &str, ty: &str, dialect: PapyrusDialect) -> bool {
    normalize_constant_literal_text(text)
        .as_deref()
        .and_then(ConstantValue::decode)
        .is_some_and(|value| value.matches_type(ty, dialect))
}

/// Decode decimal signed values and unsigned 32-bit hexadecimal bit patterns.
/// Explicit minus retains signed-magnitude limits pending compiler evidence.
pub fn decode_integer_literal(text: &str) -> Option<i32> {
    // Unary plus remains a Folio expression extension, while declaration
    // constant syntax is restricted to an optional numeric minus.
    let normalized = if let Some(positive) = text.trim().strip_prefix('+') {
        let value = normalize_constant_literal_text(positive)?;
        if value.starts_with('-') {
            return None;
        }
        value
    } else {
        normalize_constant_literal_text(text)?
    };
    decode_integer_token(&normalized)
}

/// Decode a quoted string once, so an escaped backslash never starts another escape.
pub fn decode_string_literal(text: &str) -> Option<String> {
    decode_string_token(&normalize_constant_literal_text(text)?)
}

#[cfg(test)]
mod tests;
