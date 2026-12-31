use super::{
    HashMap, PexInstruction, PexLayout, PexTarget, PexTextField, PexValue, PexVersion,
    PexWriteError, ensure_u16,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PexStringId(u16);

impl PexStringId {
    pub const fn new(index: u16) -> Self { Self(index) }

    pub const fn index(self) -> u16 { self.0 }
}

/// Header metadata written before the PEX string table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PexHeader {
    pub(crate) target: PexTarget,
    pub(crate) pex_version: PexVersion,
    pub(crate) compilation_time: u64,
    pub(crate) source_file_name: String,
    pub(crate) user_name: String,
    pub(crate) computer_name: String,
}

impl PexHeader {
    /// Creates a deterministic Skyrim header when the caller supplies fixed metadata.
    pub fn skyrim(
        compilation_time: u64,
        source_file_name: impl Into<String>,
        user_name: impl Into<String>,
        computer_name: impl Into<String>,
    ) -> Self {
        Self::new(
            PexTarget::Skyrim,
            compilation_time,
            source_file_name,
            user_name,
            computer_name,
        )
    }

    pub fn new(
        target: PexTarget,
        compilation_time: u64,
        source_file_name: impl Into<String>,
        user_name: impl Into<String>,
        computer_name: impl Into<String>,
    ) -> Self {
        Self {
            target,
            pex_version: target.pex_version(),
            compilation_time,
            source_file_name: source_file_name.into(),
            user_name: user_name.into(),
            computer_name: computer_name.into(),
        }
    }

    pub(crate) fn read(
        target: PexTarget,
        pex_version: PexVersion,
        compilation_time: u64,
        source_file_name: String,
        user_name: String,
        computer_name: String,
    ) -> Self {
        Self {
            target,
            pex_version,
            compilation_time,
            source_file_name,
            user_name,
            computer_name,
        }
    }

    pub const fn target(&self) -> PexTarget { self.target }

    pub const fn pex_version(&self) -> PexVersion { self.pex_version }

    /// Retain the original file version when assembling a listing.
    #[must_use]
    pub const fn with_version(mut self, version: PexVersion) -> Self {
        self.pex_version = version;
        self
    }

    pub const fn compilation_time(&self) -> u64 { self.compilation_time }

    pub fn source_file_name(&self) -> &str { &self.source_file_name }

    pub fn user_name(&self) -> &str { &self.user_name }

    pub fn computer_name(&self) -> &str { &self.computer_name }
}

/// User flag table entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PexUserFlag {
    pub name: PexStringId,
    pub bit_index: u8,
}

/// Optional PEX debug information table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PexDebugInfo {
    pub modification_time: u64,
    pub functions: Vec<PexDebugFunctionInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PexDebugFunctionInfo {
    pub object_name: PexStringId,
    pub state_name: PexStringId,
    pub function_name: PexStringId,
    pub function_type: PexDebugFunctionType,
    pub instruction_line_map: Vec<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PexDebugFunctionType {
    Normal = 0,
    Getter = 1,
    Setter = 2,
    Unknown(u8),
}

impl PexDebugFunctionType {
    pub const fn from_byte(byte: u8) -> Self {
        match byte {
            0 => Self::Normal,
            1 => Self::Getter,
            2 => Self::Setter,
            tag => Self::Unknown(tag),
        }
    }

    pub const fn as_byte(self) -> u8 {
        match self {
            Self::Normal => 0,
            Self::Getter => 1,
            Self::Setter => 2,
            Self::Unknown(tag) => tag,
        }
    }
}

/// Display text can identify several encodings. Keep the common case to one
/// ID per string and only allocate alternate lists for actual duplicates.
#[derive(Debug, Clone, Default)]
struct StringLookup {
    preferred: HashMap<String, PexStringId>,
    others: HashMap<String, Vec<PexStringId>>,
}

impl StringLookup {
    fn new(strings: &[String]) -> Self {
        let mut lookup = Self::default();
        lookup.preferred.reserve(strings.len());
        for (index, text) in (0u16..).zip(strings) {
            lookup.insert(text, PexStringId::new(index));
        }
        lookup
    }

    fn insert(&mut self, text: &str, id: PexStringId) {
        if let Some(previous) = self.preferred.insert(text.to_owned(), id) {
            self.others
                .entry(text.to_owned())
                .or_default()
                .push(previous);
        }
    }

    fn utf8(&mut self, text: &str, layout: &PexLayout) -> Option<PexStringId> {
        let preferred = self.preferred.get_mut(text)?;
        // The layout is editable independently of the table. Recheck the
        // selected ID and promote a matching alternate for subsequent lookups.
        let matches =
            |id| layout.encoded_text(PexTextField::String(id).slot(), text) == text.as_bytes();
        if layout.has_legacy_text() && !matches(*preferred) {
            let other = self
                .others
                .get_mut(text)?
                .iter_mut()
                .rev()
                .find(|id| matches(**id))?;
            std::mem::swap(preferred, other);
        }
        Some(*preferred)
    }
}

/// In-memory PEX file model for Skyrim-family PEX files.
#[derive(Debug, Clone)]
pub struct PexFile {
    pub(crate) header: PexHeader,
    pub(crate) strings: Vec<String>,
    // Read-only inspection and declaration extraction need no reverse index.
    string_lookup: Option<StringLookup>,
    /// Encoding choices omitted from the executable model.
    pub layout: super::PexLayout,
    pub(crate) incomplete: bool,
    pub debug_info: Option<PexDebugInfo>,
    pub user_flags: Vec<PexUserFlag>,
    pub objects: Vec<PexObject>,
}

impl PartialEq for PexFile {
    fn eq(&self, other: &Self) -> bool {
        self.header == other.header
            && self.incomplete == other.incomplete
            && self.layout == other.layout
            && self.strings == other.strings
            && self.debug_info == other.debug_info
            && self.user_flags == other.user_flags
            && self.objects == other.objects
    }
}

impl PexFile {
    pub fn new(header: PexHeader) -> Self {
        tracing::trace!(target = %header.target().id(), "creating PEX model");
        Self {
            header,
            strings: Vec::new(),
            string_lookup: None,
            layout: super::PexLayout::default(),
            incomplete: false,
            debug_info: None,
            user_flags: Vec::new(),
            objects: Vec::new(),
        }
    }

    pub const fn target(&self) -> PexTarget { self.header.target() }

    pub const fn header(&self) -> &PexHeader { &self.header }

    /// Whether all structural boundaries and references were decoded.
    pub const fn is_complete(&self) -> bool { !self.incomplete }

    /// Reuse an entry only when its preserved bytes match the supplied UTF-8.
    /// # Errors
    /// Rejects format limits and a conflicting layout for the new entry.
    pub fn intern(&mut self, text: impl AsRef<str>) -> Result<PexStringId, PexWriteError> {
        let text = text.as_ref();
        let lookup = self
            .string_lookup
            .get_or_insert_with(|| StringLookup::new(&self.strings));
        if let Some(id) = lookup.utf8(text, &self.layout) {
            tracing::trace!(id = id.index(), "reusing PEX string");
            return Ok(id);
        }
        if self.layout.has_legacy_text()
            && self.layout.encoded_text(3 + self.strings.len(), text) != text.as_bytes()
        {
            return Err(PexWriteError::LayoutConflict(
                "new string slot requires a different encoding",
            ));
        }
        self.push_string(text)
    }

    /// Append an entry even if another ID has identical content.
    /// # Errors
    /// Returns an error when the string or table exceeds the binary format limits.
    pub fn push_string(&mut self, text: impl Into<String>) -> Result<PexStringId, PexWriteError> {
        let text = text.into();
        if self.strings.len() >= u16::MAX as usize {
            return Err(PexWriteError::CountTooLarge {
                what: "string table",
                len: self.strings.len() + 1,
            });
        }
        let encoded = self.layout.encoded_text(3 + self.strings.len(), &text);
        ensure_u16("string length", encoded.len())?;

        let id = PexStringId::new(ensure_u16("string table", self.strings.len())?);
        tracing::trace!(id = id.index(), len = text.len(), "appended PEX string");
        if let Some(lookup) = &mut self.string_lookup {
            lookup.insert(&text, id);
        }
        self.strings.push(text);
        Ok(id)
    }

    pub fn string_table(&self) -> &[String] { &self.strings }

    /// Resolve an identifier, including references from partially decoded input.
    pub fn resolve_string(&self, id: PexStringId) -> Option<&str> {
        self.strings
            .get(usize::from(id.index()))
            .map(String::as_str)
    }
}

impl Default for PexFile {
    fn default() -> Self { Self::new(PexHeader::skyrim(0, "", "", "")) }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PexObject {
    pub name: PexStringId,
    pub parent_class_name: PexStringId,
    pub documentation_string: PexStringId,
    pub user_flags: u32,
    pub auto_state_name: PexStringId,
    pub variables: Vec<PexVariable>,
    pub properties: Vec<PexProperty>,
    pub states: Vec<PexState>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PexVariable {
    pub name: PexStringId,
    pub type_name: PexStringId,
    pub user_flags: u32,
    pub default_value: PexValue,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PexProperty {
    pub name: PexStringId,
    pub type_name: PexStringId,
    pub documentation_string: PexStringId,
    pub user_flags: u32,
    pub is_readable: bool,
    pub is_writable: bool,
    pub is_auto: bool,
    pub auto_var: Option<PexStringId>,
    pub read_function: Option<PexFunction>,
    pub write_function: Option<PexFunction>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PexState {
    pub name: PexStringId,
    pub functions: Vec<PexFunction>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PexFunction {
    pub name: PexStringId,
    pub return_type_name: PexStringId,
    pub documentation_string: PexStringId,
    pub user_flags: u32,
    pub is_global: bool,
    pub is_native: bool,
    pub parameters: Vec<PexParameter>,
    pub locals: Vec<PexLocal>,
    pub instructions: Vec<PexInstruction>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PexParameter {
    pub name: PexStringId,
    pub type_name: PexStringId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PexLocal {
    pub name: PexStringId,
    pub type_name: PexStringId,
}
