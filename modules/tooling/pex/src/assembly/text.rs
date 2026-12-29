//! Both syntaxes are line-oriented. A semicolon in a quoted string is data.
use std::{collections::VecDeque, ops::RangeInclusive, str::FromStr};

use super::{AssemblyError, Result, Syntax};

#[derive(Debug)]
pub(super) struct Word {
    pub text: String,
    pub quoted: bool,
}

#[derive(Debug)]
pub(super) struct Line {
    pub number: usize,
    pub command: String,
    pub args: Vec<Word>,
    pub source_position: Option<u16>,
}

impl Line {
    pub fn error(&self, message: impl Into<String>) -> AssemblyError {
        AssemblyError::at(self.number, message)
    }

    pub fn arg(&self, index: usize) -> Result<&Word> {
        self.args.get(index).ok_or_else(|| {
            self.error(format!(
                "missing argument {} of {}",
                index + 1,
                self.command
            ))
        })
    }

    pub fn bare(&self, index: usize) -> Result<&str> {
        let arg = self.arg(index)?;
        if arg.quoted {
            return Err(self.error(format!("unexpected quoted argument to {}", self.command)));
        }
        Ok(&arg.text)
    }

    pub fn quoted(&self, index: usize) -> Result<&str> {
        let arg = self.arg(index)?;
        if !arg.quoted {
            return Err(self.error(format!("expected quoted string in {}", self.command)));
        }
        Ok(&arg.text)
    }

    pub fn number<T: FromStr>(&self, index: usize) -> Result<T> {
        let text = self.bare(index)?;
        text.parse().map_err(|_invalid| {
            self.error(format!(
                "invalid or out-of-range number '{text}' in {}",
                self.command
            ))
        })
    }
}

/// Consume the document in order, retaining source locations for label fixups.
pub(super) struct Lines {
    rows: VecDeque<Line>,
    end: usize,
}

impl Lines {
    pub fn new(text: &str, syntax: Syntax) -> Result<Self> {
        let mut rows = VecDeque::new();
        let mut end = 1;
        for (number, raw) in (1..).zip(text.lines()) {
            end = number + 1;
            let raw = raw.trim_start();
            if raw.is_empty() || raw.starts_with(';') {
                continue;
            }
            let split = raw.find([' ', '\t', ';']).unwrap_or(raw.len());
            let command = raw[..split].to_ascii_lowercase();
            let mut rest = raw[split..].trim_start();
            let mut args = Vec::new();
            if command == ".layout" {
                // A JSON object may contain quoted semicolons and JSON-specific escapes.
                args.push(Word {
                    text: rest.to_owned(),
                    quoted: false,
                });
                rest = "";
            }
            while !rest.is_empty() && !rest.starts_with(';') {
                let quoted = rest.starts_with('"');
                let text = if quoted {
                    let (text, remaining) = read_quoted(rest, number, syntax)?;
                    rest = remaining;
                    text
                } else {
                    let at = rest.find([' ', '\t', ';']).unwrap_or(rest.len());
                    let text = rest[..at].to_owned();
                    rest = &rest[at..];
                    text
                };
                args.push(Word { text, quoted });
                rest = rest.trim_start();
            }
            let source_position = parse_comment(rest, number)?;
            rows.push_back(Line {
                number,
                command,
                args,
                source_position,
            });
        }
        Ok(Self { rows, end })
    }

    pub fn at(&self, command: &str) -> bool {
        self.rows
            .front()
            .is_some_and(|line| line.command.eq_ignore_ascii_case(command))
    }

    pub fn next(&mut self) -> Result<Line> {
        self.rows
            .pop_front()
            .ok_or_else(|| AssemblyError::at(self.end, "unexpected end of assembly"))
    }

    pub fn read(&mut self, command: &str, count: RangeInclusive<usize>) -> Result<Line> {
        let line = self.next()?;
        if !line.command.eq_ignore_ascii_case(command) {
            return Err(line.error(format!("expected {command}, found {}", line.command)));
        }
        if !count.contains(&line.args.len()) {
            return Err(line.error(format!(
                "wrong number of arguments to {command} (got {})",
                line.args.len()
            )));
        }
        Ok(line)
    }

    pub fn marker(&mut self, command: &str) -> Result<()> { self.read(command, 0..=0).map(|_| ()) }

    pub fn finish(self) -> Result<()> {
        if let Some(line) = self.rows.front() {
            return Err(line.error(format!("unexpected {} after .endObjectTable", line.command)));
        }
        Ok(())
    }
}

fn parse_comment(comment: &str, line: usize) -> Result<Option<u16>> {
    let Some(comment) = comment.strip_prefix(';') else {
        return Ok(None);
    };
    let mut parts = comment.split_whitespace();
    if !parts
        .next()
        .is_some_and(|marker| marker.eq_ignore_ascii_case("@line"))
    {
        return Ok(None);
    }
    match parts.next() {
        Some("??") => Ok(None),
        Some(value) => value
            .parse()
            .map(Some)
            .map_err(|cause| AssemblyError::at(line, "invalid ;@line number").because(cause)),
        None => Err(AssemblyError::at(line, "missing ;@line number")),
    }
}

fn read_quoted(text: &str, line: usize, syntax: Syntax) -> Result<(String, &str)> {
    let mut value = String::new();
    let mut chars = text[1..].char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => {
                let rest = &text[i + 2..];
                if !rest.is_empty() && !rest.starts_with([' ', '\t', ';']) {
                    return Err(AssemblyError::at(line, "expected whitespace after string"));
                }
                return Ok((value, rest));
            },
            '\\' => match chars.next().map(|(_, c)| c) {
                Some('\\') => value.push('\\'),
                Some('"') => value.push('"'),
                Some('n') => value.push('\n'),
                Some('t') => value.push('\t'),
                Some('r') if syntax == Syntax::Folio => value.push('\r'),
                Some('0') if syntax == Syntax::Folio => value.push('\0'),
                Some(c) => {
                    return Err(AssemblyError::at(
                        line,
                        format!("unsupported string escape \\{c}"),
                    ));
                },
                None => break,
            },
            _ => value.push(c),
        }
    }
    Err(AssemblyError::at(line, "unterminated string"))
}

pub(super) fn quote(text: &str, syntax: Syntax) -> Result<String> {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' if syntax == Syntax::Folio => out.push_str("\\r"),
            '\0' if syntax == Syntax::Folio => out.push_str("\\0"),
            '\r' | '\0' => {
                return Err(AssemblyError::new(format!(
                    "CK assembly cannot preserve U+{:04X} in a string, use .fpas",
                    u32::from(ch)
                )));
            },
            _ => out.push(ch),
        }
    }
    out.push('"');
    Ok(out)
}
