//! Compare the decoded meaning of declarations and instructions separately
//! from physical layout and metadata. Original offsets remain attached to each side.
use std::collections::{HashMap, VecDeque};

use folio_format_pex::{
    PexFile, PexFunction, PexInspection, PexInstruction, PexMemberId, PexMemberKind, PexStringId,
    PexValue,
};
use serde::Serialize;

use crate::decompile::{Declarations, MemberDecompiler};

mod code;
mod declarations;
mod patch;
pub use patch::verify_patch;

#[derive(Debug, Clone, Serialize)]
pub struct Change {
    /// layout, metadata, interface, storage, code or source
    pub category: &'static str,
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instruction: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl Change {
    fn new(
        category: &'static str,
        path: impl Into<String>,
        before: Option<String>,
        after: Option<String>,
    ) -> Self {
        Self {
            category,
            path: path.into(),
            before,
            after,
            instruction: None,
            before_offset: None,
            after_offset: None,
            detail: None,
        }
    }
}

/// Report all changed layers. Optional PSC comparisons augment the bytecode
/// report only for members with changes, using one context per object.
#[tracing::instrument(skip_all, fields(phase = "pex.diff", source))]
pub fn compare(
    before: &PexInspection,
    before_bytes: &[u8],
    after: &PexInspection,
    after_bytes: &[u8],
    source: bool,
    declarations: Option<&Declarations<'_>>,
) -> Vec<Change> {
    if !before_bytes.is_empty() && before_bytes == after_bytes {
        return Vec::new();
    }
    let mut symbols = HashMap::new();
    let left = Side::new(before, &mut symbols);
    let right = Side::new(after, &mut symbols);
    let mut changes = Vec::new();
    declarations::compare(&left, &right, &mut changes);
    code::compare(&left, &right, &mut changes, source, declarations);
    if before_bytes != after_bytes
        && (changes.is_empty()
            || !before.file.is_complete()
            || !after.file.is_complete()
            || before.file.layout != after.file.layout)
    {
        // Include exact physical evidence for differences outside the executable
        // model, such as raw flags, legacy text and trailing bytes.
        let describe =
            |bytes: &[u8]| format!("{} bytes, BLAKE3 {}", bytes.len(), blake3::hash(bytes));
        let first = before_bytes
            .iter()
            .zip(after_bytes)
            .take_while(|(a, b)| a == b)
            .count();
        let mut delta = Change::new(
            "layout",
            "binary",
            Some(describe(before_bytes)),
            Some(describe(after_bytes)),
        );
        delta.before_offset = Some(first);
        delta.after_offset = Some(first);
        if !before.file.is_complete() || !after.file.is_complete() {
            delta.detail =
                Some("Comparison is limited to decoded records. Other bytes may differ.".into());
        }
        changes.push(delta);
    }
    tracing::debug!(changes = changes.len(), "compared PEX files");
    changes
}

/// Map corresponding text once. Comparing an operand then costs one integer
/// comparison even when thousands of instructions share a large literal.
struct Side<'a> {
    file: &'a PexFile,
    offsets: &'a [Vec<usize>],
    symbols: Vec<u32>,
    labels: Vec<String>,
}

impl<'a> Side<'a> {
    fn new(inspection: &'a PexInspection, shared: &mut HashMap<&'a str, u32>) -> Self {
        let mut symbols = Vec::new();
        let mut labels = Vec::new();
        for text in inspection.file.string_table() {
            let next = u32::try_from(shared.len()).expect("two u16 string tables fit in u32");
            symbols.push(*shared.entry(text.as_str()).or_insert(next));
            labels.push(preview(text, 100));
        }
        Self {
            file: &inspection.file,
            offsets: &inspection.instruction_offsets,
            symbols,
            labels,
        }
    }

    fn key(&self, id: PexStringId) -> u32 {
        self.symbols
            .get(usize::from(id.index()))
            .copied()
            .unwrap_or(0x8000_0000 | u32::from(id.index()))
    }

    fn name(&self, id: PexStringId) -> &str {
        self.labels
            .get(usize::from(id.index()))
            .map_or("<unresolved>", String::as_str)
    }

    fn value(&self, value: PexValue) -> String {
        match value {
            PexValue::None => "None".into(),
            PexValue::Identifier(id) => format!("id({})", self.name(id)),
            PexValue::String(id) => format!("{:?}", self.name(id)),
            PexValue::Bool(value) => value.to_string(),
            PexValue::Integer(value) => value.to_string(),
            PexValue::Float(value) => format!("{value:?} [0x{:08X}]", value.to_bits()),
        }
    }
}

fn preview(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let end = text.floor_char_boundary(limit);
    let hash = blake3::hash(text.as_bytes()).to_hex();
    format!("{}… [{} bytes, {}]", &text[..end], text.len(), &hash[..16])
}

fn same_value(left: &Side<'_>, a: PexValue, right: &Side<'_>, b: PexValue) -> bool {
    match (a, b) {
        (PexValue::Identifier(a), PexValue::Identifier(b))
        | (PexValue::String(a), PexValue::String(b)) => left.key(a) == right.key(b),
        (PexValue::Float(a), PexValue::Float(b)) => a.to_bits() == b.to_bits(),
        _ => a == b,
    }
}

/// Match by semantic identity and occurrence, without a quadratic scan for
/// duplicates. Preserve the left order and append additions in right order.
#[derive(Clone, Copy)]
struct Pair {
    left: Option<usize>,
    right: Option<usize>,
}

fn align<K: Eq + std::hash::Hash>(
    left: impl Iterator<Item = K>,
    right: impl Iterator<Item = K>,
) -> Vec<Pair> {
    let mut available: HashMap<K, VecDeque<usize>> = HashMap::new();
    let mut used = Vec::new();
    for (index, key) in right.enumerate() {
        available.entry(key).or_default().push_back(index);
        used.push(false);
    }
    let mut pairs = Vec::new();
    for (index, key) in left.enumerate() {
        let right = available.get_mut(&key).and_then(VecDeque::pop_front);
        if let Some(i) = right {
            used[i] = true;
        }
        pairs.push(Pair {
            left: Some(index),
            right,
        });
    }
    for (index, found) in used.into_iter().enumerate() {
        if !found {
            pairs.push(Pair {
                left: None,
                right: Some(index),
            });
        }
    }
    pairs
}

fn record(
    changes: &mut Vec<Change>,
    category: &'static str,
    path: &str,
    a: impl Into<String>,
    b: impl Into<String>,
) {
    let a = a.into();
    let b = b.into();
    if a != b {
        changes.push(Change::new(category, path, Some(a), Some(b)));
    }
}

#[cfg(test)]
mod tests;
