//! Sparse wire choices that are not part of the Papyrus program.
//! Indices refer to declaration order, so editing one function does not shift
//! the encodings of operands in another.
use std::collections::BTreeMap;

use encoding_rs::WINDOWS_1252;
use serde::{Deserialize, Serialize};

use super::{Endianness, PexStringId, PexWriteError};

/// Locations of the length-prefixed strings in a Skyrim PEX.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PexTextField {
    Source,
    User,
    Computer,
    String(PexStringId),
}

impl PexTextField {
    pub(crate) fn slot(self) -> usize {
        match self {
            Self::Source => 0,
            Self::User => 1,
            Self::Computer => 2,
            Self::String(id) => 3 + usize::from(id.index()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ObjectLength {
    Inclusive,
    Swapped,
    SwappedInclusive,
    Fixed { stored: u32, body: u32 },
}

impl ObjectLength {
    pub(crate) fn classify(stored: u32, body: u32) -> Option<Self> {
        if stored == body {
            None
        } else if body.checked_add(4) == Some(stored) {
            Some(Self::Inclusive)
        } else if stored.swap_bytes() == body {
            Some(Self::Swapped)
        } else if body.checked_add(4) == Some(stored.swap_bytes()) {
            Some(Self::SwappedInclusive)
        } else {
            Some(Self::Fixed { stored, body })
        }
    }

    pub(crate) fn encode(self, len: u32) -> Result<u32, PexWriteError> {
        let inclusive = || {
            len.checked_add(4)
                .ok_or(PexWriteError::ObjectTooLarge { len: len as usize })
        };
        match self {
            Self::Inclusive => inclusive(),
            Self::Swapped => Ok(len.swap_bytes()),
            Self::SwappedInclusive => inclusive().map(u32::swap_bytes),
            Self::Fixed { stored, body } if body == len => Ok(stored),
            Self::Fixed { .. } => Err(PexWriteError::LayoutConflict(
                "object size uses an unknown convention and its body changed length",
            )),
        }
    }
}

/// Binary details retained by the external reader and Folio assembly.
/// Entries are sparse; a generated Skyrim file uses the empty layout.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PexLayout {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) byte_order: Option<Endianness>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) object_lengths: BTreeMap<usize, ObjectLength>,
    // First three slots are the source, user, and host fields. The remainder are string IDs + 3.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) original_text: BTreeMap<usize, Vec<u8>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) debug_flag: Option<u8>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) property_bits: BTreeMap<usize, u8>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) function_bits: BTreeMap<usize, u8>,
    // Zero denotes variable initializers. Other slots are one-based function ordinals.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) bool_bytes: BTreeMap<usize, BTreeMap<usize, u8>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) trailing: Vec<u8>,
}

impl PexLayout {
    /// Original non-UTF-8 bytes. Absence means the UTF-8 value is authoritative.
    pub fn original_text(&self, field: PexTextField) -> Option<&[u8]> {
        self.original_text.get(&field.slot()).map(Vec::as_slice)
    }

    /// Stale overrides are ignored if the user edited the decoded string.
    pub fn set_original_text(&mut self, field: PexTextField, bytes: Vec<u8>) {
        self.original_text.insert(field.slot(), bytes);
    }

    pub fn is_empty(&self) -> bool { self == &Self::default() }

    pub fn endianness(&self) -> Endianness { self.byte_order.unwrap_or(Endianness::Big) }

    pub fn has_legacy_text(&self) -> bool { !self.original_text.is_empty() }

    /// Bytes with no documented meaning cannot safely follow renumbered strings.
    pub(crate) fn check_reorder(&self) -> Result<(), PexWriteError> {
        if !self.trailing.is_empty()
            || !self.function_bits.is_empty()
            || !self.property_bits.is_empty()
        {
            return Err(PexWriteError::LayoutConflict(
                "unknown flag bits or trailing bytes may reference the original layout",
            ));
        }
        Ok(())
    }

    pub(crate) fn encoded_text<'a>(&'a self, slot: usize, text: &'a str) -> &'a [u8] {
        if let Some(raw) = self.original_text.get(&slot)
            && legacy_text(raw) == text
        {
            return raw;
        }
        text.as_bytes()
    }

    pub(crate) fn check(&self, objects: usize, strings: usize) -> Result<(), PexWriteError> {
        if self.debug_flag == Some(0)
            || self.function_bits.values().any(|bits| bits & 3 != 0)
            || self.property_bits.values().any(|bits| bits & 7 != 0)
            || self
                .bool_bytes
                .values()
                .flat_map(BTreeMap::values)
                .any(|val| *val == 0)
            || self.object_lengths.keys().any(|index| *index >= objects)
            || self
                .original_text
                .iter()
                .any(|(index, raw)| *index >= strings + 3 || raw.len() > usize::from(u16::MAX))
        {
            return Err(PexWriteError::LayoutConflict(
                "invalid wire overrides or out-of-range layout entries",
            ));
        }
        Ok(())
    }
}

pub(crate) fn legacy_text(bytes: &[u8]) -> String {
    WINDOWS_1252
        .decode_without_bom_handling(bytes)
        .0
        .into_owned()
}

/// Wire slots are tracked independently of the encoded widths and string table.
#[derive(Debug, Default)]
pub(crate) struct Slots {
    pub(crate) text: usize,
    pub(crate) property: usize,
    pub(crate) function: usize,
    pub(crate) variable: usize,
    pub(crate) operand: usize,
    pub(crate) in_function: bool,
}

impl Slots {
    pub(crate) fn start_function(&mut self) -> usize {
        let index = self.function;
        self.function += 1;
        self.operand = 0;
        self.in_function = true;
        index
    }

    pub(crate) fn next_bool(&mut self) -> (usize, usize) {
        if self.in_function {
            let index = self.operand;
            self.operand += 1;
            (self.function, index)
        } else {
            let index = self.variable;
            self.variable += 1;
            (0, index)
        }
    }
}

#[cfg(test)]
mod tests;
