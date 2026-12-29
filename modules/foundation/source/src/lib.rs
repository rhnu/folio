//! File identity and byte-based source locations shared by compiler layers.

use std::sync::Arc;

/// Identifies one source file within an analysis session.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FileId(pub u32);

/// A half-open byte range in UTF-8 source text.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TextRange {
    pub start: usize,
    pub end: usize,
}

impl TextRange {
    /// Returns a valid half-open range, if the end is not before the start.
    pub const fn new(start: usize, end: usize) -> Option<Self> {
        if start <= end {
            Some(Self { start, end })
        } else {
            None
        }
    }
}

/// A file-qualified source range.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SourceSpan {
    pub file: FileId,
    pub range: TextRange,
}

/// Monotonically changing input revision within an analysis session.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Revision(pub u64);

/// Byte offsets of line starts, including the empty final line after a terminator.
/// LF, CR and CRLF each advance one line. The interior of CRLF stays on the first.
pub fn line_starts(text: &str) -> impl Iterator<Item = usize> { starts_through(text, text.len()) }

fn starts_through(text: &str, end: usize) -> impl Iterator<Item = usize> {
    let bytes = text.as_bytes();
    std::iter::once(0).chain(
        bytes[..end]
            .iter()
            .enumerate()
            .filter_map(move |(i, byte)| {
                // Inspect the original text even when a position ends between CR and LF.
                match byte {
                    b'\n' => Some(i + 1),
                    b'\r' if bytes.get(i + 1) != Some(&b'\n') => Some(i + 1),
                    _ => None,
                }
            }),
    )
}

/// Locate one byte boundary without allocating a full index for a single query.
pub fn line_col(text: &str, offset: usize) -> Option<(usize, usize)> {
    if !text.is_char_boundary(offset) {
        return None;
    }
    let (line, start) = starts_through(text, offset).enumerate().last()?;
    Some((line, offset - start))
}

/// Converts byte offsets to zero-based line and byte-column positions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LineIndex {
    text: Arc<str>,
    line_starts: Vec<usize>,
}

impl LineIndex {
    /// Indexes line starts without changing or normalizing the source text.
    pub fn new(text: &str) -> Self { Self::from_arc(Arc::from(text)) }

    /// Keep an existing immutable source buffer for byte and UTF-8 boundary checks.
    pub fn from_arc(text: Arc<str>) -> Self {
        let line_starts = line_starts(&text).collect();
        Self { text, line_starts }
    }

    /// Returns a zero-based line and byte column at a UTF-8 boundary.
    pub fn line_col(&self, offset: usize) -> Option<(usize, usize)> {
        if offset > self.text.len() || !self.text.is_char_boundary(offset) {
            return None;
        }
        let line = self.line_starts.partition_point(|start| *start <= offset) - 1;
        Some((line, offset - self.line_starts[line]))
    }

    /// Returns a source byte offset from a zero-based line and byte column.
    pub fn offset(&self, line: usize, byte_col: usize) -> Option<usize> {
        let start = *self.line_starts.get(line)?;
        let offset = start.checked_add(byte_col)?;
        // The next line's start belongs to that line, even when the previous
        // line ends in CRLF. EOF belongs to the final line.
        let in_line = self
            .line_starts
            .get(line + 1)
            .map_or(offset <= self.text.len(), |next| offset < *next);
        (in_line && self.text.is_char_boundary(offset)).then_some(offset)
    }

    /// Returns the number of lines, including a trailing empty line after a newline.
    pub fn line_count(&self) -> usize { self.line_starts.len() }
}

#[cfg(test)]
mod tests;
