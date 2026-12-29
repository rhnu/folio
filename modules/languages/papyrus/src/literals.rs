//! Literal decoding shared by lowering and editor value previews.

use std::sync::Arc;

use crate::{PapyrusDialect, SyntaxKind, SyntaxNode, lexer::literal_tokens};

/// The parser already classified literal expressions. Only unary minus needs
/// a shape check, and trivia between the sign and its number is insignificant.
fn source_literal(node: &SyntaxNode) -> Option<(SyntaxKind, String)> {
    let mut tokens = node
        .descendants_with_tokens()
        .filter_map(rowan::NodeOrToken::into_token)
        .filter(|token| !token.kind().is_trivia());
    match node.kind() {
        SyntaxKind::LiteralExpr => {
            let token = tokens.next()?;
            Some((token.kind(), token.text().to_owned()))
        },
        SyntaxKind::UnaryExpr if tokens.next()?.kind() == SyntaxKind::Minus => {
            let token = tokens.next()?;
            (token.kind() == SyntaxKind::Number && tokens.next().is_none())
                .then(|| (SyntaxKind::Number, format!("-{}", token.text())))
        },
        _ => None,
    }
}

/// Normalize literal syntax from either source or an external declaration carrier.
/// This validates shape only: type/range/escape validation belongs to the decoders.
/// An interior physical newline needs a backslash to continue the expression.
pub fn normalize_constant_literal_text(text: &str) -> Option<String> {
    normalized_literal(text).map(|(_, spelling)| spelling)
}

fn normalized_literal(text: &str) -> Option<(SyntaxKind, String)> {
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
            Some((token.kind, token.text(text).to_owned()))
        },
        [minus, value] if minus.kind == SyntaxKind::Minus && value.kind == SyntaxKind::Number => {
            Some((SyntaxKind::Number, format!("-{}", value.text(text))))
        },
        _ => None,
    }
}

/// Declaration spelling and its decoded value are shared by every use, including
/// calls that omit a default. Malformed literals retain their spelling for diagnostics.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Constant(Arc<ConstantData>);

#[derive(Debug, PartialEq, Eq, Hash)]
struct ConstantData {
    spelling: String,
    value: Result<ConstantValue, InvalidConstant>,
}

#[derive(Debug, PartialEq, Eq, Hash)]
enum InvalidConstant {
    NonLiteral,
    Malformed,
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub enum ConstantValue {
    None,
    Bool(bool),
    Int(i32),
    /// Single-precision representation preserves signed zero and supports equality.
    FloatBits(u32),
    String(Arc<str>),
}

impl From<String> for Constant {
    fn from(spelling: String) -> Self {
        // External declarations supply untrusted text and need full tokenization.
        let value = ConstantValue::parse(&spelling);
        Self(Arc::new(ConstantData { spelling, value }))
    }
}

impl From<&str> for Constant {
    fn from(text: &str) -> Self { text.to_owned().into() }
}

impl Constant {
    /// Decode a source literal from the existing CST without tokenizing it again.
    pub fn from_source(node: &SyntaxNode) -> Self {
        let (spelling, value) = match source_literal(node) {
            Some((kind, spelling)) => {
                let value =
                    ConstantValue::from_token(kind, &spelling).ok_or(InvalidConstant::Malformed);
                (spelling, value)
            },
            None => (node.text().to_string(), Err(InvalidConstant::NonLiteral)),
        };
        Self(Arc::new(ConstantData { spelling, value }))
    }

    pub(crate) fn is_literal(&self) -> bool {
        !matches!(self.0.value, Err(InvalidConstant::NonLiteral))
    }

    pub fn spelling(&self) -> &str { &self.0.spelling }

    pub fn value(&self) -> Option<&ConstantValue> { self.0.value.as_ref().ok() }

    /// Direct unary minus accepts the decimal minimum and uses a signed
    /// magnitude for high-bit hex operands, unlike runtime integer negation.
    pub fn negated_integer(&self) -> Option<i32> {
        let digits = self.spelling().trim();
        if !self.is_literal() || digits.starts_with('-') {
            return None;
        }
        if let Some(ConstantValue::Int(value)) = self.value()
            && *value >= 0
        {
            return Some(-value);
        }
        integer_digits(digits, true)
    }

    pub fn matches_type(&self, ty: &str, dialect: PapyrusDialect) -> bool {
        self.value()
            .is_some_and(|value| value.matches_type(ty, dialect))
    }
}

impl ConstantValue {
    fn matches_type(&self, ty: &str, dialect: PapyrusDialect) -> bool {
        let ty = ty.trim();
        match self {
            Self::FloatBits(_) => ty.eq_ignore_ascii_case("float"),
            Self::Int(_) => ty.eq_ignore_ascii_case("int") || ty.eq_ignore_ascii_case("float"),
            Self::String(_) => ty.eq_ignore_ascii_case("string"),
            Self::Bool(_) => ty.eq_ignore_ascii_case("bool"),
            Self::None => dialect
                .type_shape(ty)
                .is_some_and(|(element, array)| array || !dialect.is_primitive(element)),
        }
    }

    /// Decode an expression literal without retaining its spelling.
    pub fn decode(text: &str) -> Option<Self> { Self::parse(text).ok() }

    fn parse(text: &str) -> Result<Self, InvalidConstant> {
        let (kind, spelling) = normalized_literal(text).ok_or(InvalidConstant::NonLiteral)?;
        Self::from_token(kind, &spelling).ok_or(InvalidConstant::Malformed)
    }

    fn from_token(kind: SyntaxKind, spelling: &str) -> Option<Self> {
        match kind {
            SyntaxKind::Number if spelling.contains('.') => spelling
                .parse::<f32>()
                .ok()
                .filter(|n| n.is_finite())
                .map(|n| Self::FloatBits(n.to_bits())),
            SyntaxKind::Number => integer_value(spelling).map(Self::Int),
            SyntaxKind::String => string_value(spelling).map(|s| Self::String(s.into())),
            SyntaxKind::Ident if spelling.eq_ignore_ascii_case("none") => Some(Self::None),
            SyntaxKind::Ident if spelling.eq_ignore_ascii_case("true") => Some(Self::Bool(true)),
            SyntaxKind::Ident if spelling.eq_ignore_ascii_case("false") => Some(Self::Bool(false)),
            _ => None,
        }
    }
}

/// Declaration constants allow Int-to-Float widening and None reference initialization.
pub fn constant_literal_matches_type(text: &str, ty: &str, dialect: PapyrusDialect) -> bool {
    ConstantValue::decode(text).is_some_and(|value| value.matches_type(ty, dialect))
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
    integer_value(&normalized)
}

fn integer_value(normalized: &str) -> Option<i32> {
    let (negative, digits) = if let Some(digits) = normalized.strip_prefix('-') {
        (true, digits)
    } else {
        (false, normalized)
    };
    integer_digits(digits, negative)
}

fn integer_digits(digits: &str, negative: bool) -> Option<i32> {
    let (radix, digits) = match digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        Some(hex) => (16, hex),
        None => (10, digits),
    };
    if digits.is_empty()
        || !digits.bytes().all(|byte| match radix {
            16 => byte.is_ascii_hexdigit(),
            _ => byte.is_ascii_digit(),
        })
    {
        return None;
    }
    let magnitude = i64::from_str_radix(digits, radix).ok()?;
    if radix == 16 && !negative {
        // SDK masks use the high bit: 0x80000000 is MIN, 0xFFFFFFFF is -1.
        let bits = u32::try_from(magnitude).ok()?;
        return Some(i32::from_ne_bytes(bits.to_ne_bytes()));
    }
    let value = if negative { -magnitude } else { magnitude };
    i32::try_from(value).ok()
}

/// Decode a quoted string once, so an escaped backslash never starts another escape.
pub fn decode_string_literal(text: &str) -> Option<String> {
    string_value(&normalize_constant_literal_text(text)?)
}

fn string_value(normalized: &str) -> Option<String> {
    let body = normalized.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            if matches!(ch, '"' | '\n' | '\r') {
                return None;
            }
            out.push(ch);
            continue;
        }
        out.push(match chars.next()? {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            '\\' => '\\',
            '"' => '"',
            _ => return None,
        });
    }
    Some(out)
}

#[cfg(test)]
mod tests;
