use folio_source::TextRange;

use crate::SyntaxKind as K;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LexToken {
    pub kind: K,
    pub range: TextRange,
}

impl LexToken {
    pub fn text<'a>(&self, source: &'a str) -> &'a str {
        &source[self.range.start..self.range.end]
    }
}

/// Keywords are case sensitive. Accessor names are contextual within a property.
pub fn is_keyword(text: &str) -> bool {
    matches!(
        text,
        "script"
            | "impl"
            | "module"
            | "import"
            | "as"
            | "fn"
            | "property"
            | "event"
            | "state"
            | "pub"
            | "export"
            | "private"
            | "inline"
            | "global"
            | "native"
            | "auto"
            | "override"
            | "let"
            | "var"
            | "const"
            | "if"
            | "else"
            | "while"
            | "return"
            | "true"
            | "false"
            | "none"
            | "new"
            | "self"
            | "parent"
    )
}

pub fn is_identifier(text: &str) -> bool {
    let mut bytes = text.bytes();
    matches!(bytes.next(), Some(b'_' | b'a'..=b'z' | b'A'..=b'Z'))
        && bytes.all(identifier_part)
        && !is_keyword(text)
}

fn identifier_part(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Preserve all original bytes. A line break has no grammatical significance.
pub fn lex(source: &str) -> Vec<LexToken> {
    let mut result = Vec::new();
    let mut start = 0;
    while start < source.len() {
        let (kind, length) = token(&source[start..]);
        let end = start + length;
        result.push(LexToken {
            kind,
            range: TextRange { start, end },
        });
        start = end;
    }
    result
}

fn token(source: &str) -> (K, usize) {
    let bytes = source.as_bytes();
    match bytes {
        [b'/', b'/', ..] => {
            return (
                K::Comment,
                source.find(['\r', '\n']).unwrap_or(source.len()),
            );
        }
        [b'/', b'*', ..] => return comment(bytes),
        [b'"', ..] => return string(bytes),
        [b'0'..=b'9', ..] => return (K::Number, number_len(bytes)),
        [b'a'..=b'z' | b'A'..=b'Z' | b'_', ..] => {
            return (
                K::Ident,
                source.bytes().take_while(|b| identifier_part(*b)).count(),
            );
        }
        [b, ..] if b.is_ascii_whitespace() => {
            return (
                K::Whitespace,
                source.bytes().take_while(u8::is_ascii_whitespace).count(),
            );
        }
        _ => {}
    }
    let pair = match bytes.get(..2) {
        Some(b"?.") => K::SafeDot,
        Some(b"??") => K::Coalesce,
        Some(b"=>") => K::Arrow,
        Some(b"==") => K::EqEq,
        Some(b"!=") => K::NotEq,
        Some(b"<=") => K::LessEq,
        Some(b">=") => K::GreaterEq,
        Some(b"&&") => K::AndAnd,
        Some(b"||") => K::OrOr,
        Some(b"+=") => K::PlusEq,
        Some(b"-=") => K::MinusEq,
        Some(b"*=") => K::StarEq,
        Some(b"/=") => K::SlashEq,
        Some(b"%=") => K::PercentEq,
        _ => K::Unknown,
    };
    if pair != K::Unknown {
        return (pair, 2);
    }
    let kind = match bytes[0] {
        b'(' => K::LParen,
        b')' => K::RParen,
        b'{' => K::LBrace,
        b'}' => K::RBrace,
        b'[' => K::LBracket,
        b']' => K::RBracket,
        b'.' => K::Dot,
        b',' => K::Comma,
        b':' => K::Colon,
        b';' => K::Semicolon,
        b'@' => K::At,
        b'?' => K::Question,
        b'=' => K::Equals,
        b'+' => K::Plus,
        b'-' => K::Minus,
        b'*' => K::Star,
        b'/' => K::Slash,
        b'%' => K::Percent,
        b'<' => K::Less,
        b'>' => K::Greater,
        b'!' => K::Bang,
        _ => {
            return (
                K::Unknown,
                source.chars().next().expect("nonempty source").len_utf8(),
            );
        }
    };
    (kind, 1)
}

fn number_len(bytes: &[u8]) -> usize {
    if matches!(bytes, [b'0', b'x' | b'X', b, ..] if b.is_ascii_hexdigit()) {
        return 2 + bytes[2..]
            .iter()
            .take_while(|b| b.is_ascii_hexdigit())
            .count();
    }
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if matches!(&bytes[digits..], [b'.', b'0'..=b'9', ..]) {
        return digits
            + 1
            + bytes[digits + 1..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
    }
    digits
}

fn string(bytes: &[u8]) -> (K, usize) {
    let mut escaped = false;
    for (index, &byte) in bytes.iter().enumerate().skip(1) {
        match byte {
            b'"' if !escaped => return (K::String, index + 1),
            b'\n' | b'\r' => return (K::UnclosedString, index),
            _ => escaped = byte == b'\\' && !escaped,
        }
    }
    (K::UnclosedString, bytes.len())
}

/// Count nested block comments iteratively, including in malformed source.
fn comment(bytes: &[u8]) -> (K, usize) {
    let mut level = 1;
    let mut cursor = 2;
    while let Some(pair) = bytes.get(cursor..cursor + 2) {
        match pair {
            b"/*" => level += 1,
            b"*/" => {
                level -= 1;
                if level == 0 {
                    return (K::Comment, cursor + 2);
                }
            }
            _ => {
                cursor += 1;
                continue;
            }
        }
        cursor += 2;
    }
    (K::UnclosedComment, bytes.len())
}
