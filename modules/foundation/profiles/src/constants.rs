//! Values shared by the frontends and intermediate representations.
//! The frontend is responsible for recognizing a literal and handling trivia.

use std::sync::Arc;

use crate::PapyrusDialect;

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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ConstantValue {
    None,
    Bool(bool),
    Int(i32),
    /// Single-precision representation preserves signed zero and supports equality.
    FloatBits(u32),
    String(Arc<str>),
}

/// Construct a single literal already isolated by a frontend, or a value
/// written by constant folding. Source expressions and external declarations
/// need their language's syntax checks before conversion.
impl From<String> for Constant {
    fn from(spelling: String) -> Self {
        let value = ConstantValue::decode(&spelling).ok_or(InvalidConstant::Malformed);
        Self(Arc::new(ConstantData { spelling, value }))
    }
}

impl From<&str> for Constant {
    fn from(text: &str) -> Self { text.to_owned().into() }
}

impl Constant {
    /// Retain the original spelling when the token has been normalized.
    /// A missing token denotes a nonliteral expression. An invalid value
    /// in a recognized token still has literal syntax for diagnostics.
    pub fn from_normalized(spelling: String, token: Option<&str>) -> Self {
        let value = token
            .ok_or(InvalidConstant::NonLiteral)
            .and_then(|text| ConstantValue::decode(text).ok_or(InvalidConstant::Malformed));
        Self(Arc::new(ConstantData { spelling, value }))
    }

    pub fn is_literal(&self) -> bool { !matches!(self.0.value, Err(InvalidConstant::NonLiteral)) }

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
    pub fn matches_type(&self, ty: &str, dialect: PapyrusDialect) -> bool {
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

    /// Decode one token, including an optional minus on numeric literals.
    /// No comments, whitespace or expression syntax are consumed here.
    pub fn decode(spelling: &str) -> Option<Self> {
        if spelling.starts_with('"') {
            return decode_string_token(spelling).map(|s| Self::String(s.into()));
        }
        if spelling.eq_ignore_ascii_case("none") {
            return Some(Self::None);
        }
        if spelling.eq_ignore_ascii_case("true") {
            return Some(Self::Bool(true));
        }
        if spelling.eq_ignore_ascii_case("false") {
            return Some(Self::Bool(false));
        }
        let unsigned = spelling.strip_prefix('-').unwrap_or(spelling);
        if let Some((whole, fraction)) = unsigned.split_once('.') {
            // Rust also parses exponents, leading plus and missing decimal digits.
            // The supported literal representation uses decimal digits on both sides.
            if [whole, fraction]
                .iter()
                .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
            {
                return None;
            }
            return spelling
                .parse::<f32>()
                .ok()
                .filter(|n| n.is_finite())
                .map(|n| Self::FloatBits(n.to_bits()));
        }
        decode_integer_token(spelling).map(Self::Int)
    }
}

/// Decode a signed decimal or a hexadecimal bit pattern from one numeric token.
pub fn decode_integer_token(normalized: &str) -> Option<i32> {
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

/// Decode one quoted token. An escaped backslash never starts another escape.
pub fn decode_string_token(normalized: &str) -> Option<String> {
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
