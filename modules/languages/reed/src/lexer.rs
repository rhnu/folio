use folio_source::TextRange;

use crate::SyntaxKind as K;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LexToken {
    pub kind: K,
    pub range: TextRange,
}

impl LexToken {
    pub fn text<'a>(&self, source: &'a str) -> &'a str { &source[self.range.start..self.range.end] }
}

/// Reserved words are shared by parsing, rename and editor completion.
/// Accessor names and the member introducers `enum`, `flags` and `form` are contextual.
pub const KEYWORDS: &[&str] = &[
    "as", "auto", "break", "const", "continue", "defer", "else", "event", "export", "false", "fn",
    "for", "global", "guard", "if", "impl", "import", "in", "inline", "let", "match", "module",
    "nameof", "native", "new", "none", "override", "parent", "private", "property", "pub",
    "return", "script", "self", "state", "stateof", "true", "var", "while",
];

pub fn is_keyword(text: &str) -> bool { KEYWORDS.contains(&text) }

pub fn is_modifier(word: &str) -> bool {
    matches!(
        word,
        "pub" | "export" | "private" | "override" | "inline" | "auto" | "global" | "native"
    )
}

pub fn is_identifier(text: &str) -> bool {
    let mut bytes = text.bytes();
    matches!(bytes.next(), Some(b'_' | b'a'..=b'z' | b'A'..=b'Z'))
        && bytes.all(identifier_part)
        && !is_keyword(text)
}

fn identifier_part(byte: u8) -> bool { byte.is_ascii_alphanumeric() || byte == b'_' }

/// Preserve all original bytes. A line break has no grammatical significance.
pub fn lex(source: &str) -> Vec<LexToken> {
    let mut result = Vec::new();
    // One depth per nested interpolated string. Zero reads literal text, one
    // reads the hole, deeper braces belong to blocks inside the expression.
    let mut interpolations = Vec::new();
    let mut start = 0;
    while start < source.len() {
        let tail = &source[start..];
        let (kind, length) = if interpolations.last() == Some(&0) {
            string_part(tail, &mut interpolations)
        } else if tail.starts_with("$\"") {
            interpolations.push(0);
            (K::InterpolationStart, 2)
        } else {
            let (mut kind, length) = token(tail);
            if let Some(depth) = interpolations.last_mut() {
                match kind {
                    K::LBrace => *depth += 1,
                    K::RBrace => {
                        *depth -= 1;
                        if *depth == 0 {
                            kind = K::InterpolationClose;
                        }
                    },
                    _ => {},
                }
            }
            (kind, length)
        };
        let end = start + length;
        result.push(LexToken {
            kind,
            range: TextRange { start, end },
        });
        start = end;
    }
    result
}

fn string_part(source: &str, depths: &mut Vec<usize>) -> (K, usize) {
    let mut chars = source.char_indices().peekable();
    while let Some((offset, ch)) = chars.next() {
        match ch {
            '\\' => {
                chars.next_if(|(_, next)| !matches!(next, '\n' | '\r'));
            },
            '{' | '}' if chars.next_if(|(_, next)| *next == ch).is_some() => {},
            '"' | '\r' | '\n' | '{' | '}' if offset != 0 => return (K::StringChunk, offset),
            '"' => {
                depths.pop();
                return (K::InterpolationEnd, 1);
            },
            '\r' | '\n' => {
                // Let the parser report the missing quote and recover on the next line.
                depths.pop();
                return token(source);
            },
            '{' => {
                *depths.last_mut().expect("inside an interpolated string") = 1;
                return (K::InterpolationOpen, 1);
            },
            '}' => return (K::Unknown, 1),
            _ => {},
        }
    }
    (K::StringChunk, source.len())
}

fn token(source: &str) -> (K, usize) {
    let bytes = source.as_bytes();
    match bytes {
        [b'.', b'.', b'=', ..] => return (K::DotDotEq, 3),
        [b'?', b'?', b'=', ..] => return (K::CoalesceEq, 3),
        [b'!', b'i', b'n', rest @ ..] if !rest.first().is_some_and(|b| identifier_part(*b)) => {
            return (K::NotIn, 3);
        },
        [b'/', b'/', ..] => {
            return (
                K::Comment,
                source.find(['\r', '\n']).unwrap_or(source.len()),
            );
        },
        [b'/', b'*', ..] => return comment(bytes),
        [b'"', ..] => return string(bytes),
        [b'0'..=b'9', ..] => return (K::Number, number_len(bytes)),
        [b'a'..=b'z' | b'A'..=b'Z' | b'_', ..] => {
            return (
                K::Ident,
                source.bytes().take_while(|b| identifier_part(*b)).count(),
            );
        },
        [b, ..] if b.is_ascii_whitespace() => {
            return (
                K::Whitespace,
                source.bytes().take_while(u8::is_ascii_whitespace).count(),
            );
        },
        _ => {},
    }
    let pair = match bytes.get(..2) {
        Some(b"..") => K::DotDot,
        Some(b"?.") => K::SafeDot,
        Some(b"?[") => K::SafeBracket,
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
        Some(b"|=") => K::PipeEq,
        Some(b"&=") => K::AmpEq,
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
        b'|' => K::Pipe,
        b'&' => K::Amp,
        _ => {
            return (
                K::Unknown,
                source.chars().next().expect("nonempty source").len_utf8(),
            );
        },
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
            },
            _ => {
                cursor += 1;
                continue;
            },
        }
        cursor += 2;
    }
    (K::UnclosedComment, bytes.len())
}
