//! Editable Skyrim assembly. CK listings target `PapyrusAssembler`. Folio listings also
//! preserve binary choices such as duplicate string IDs and independent debug records.
use std::{error::Error, fmt};

use encoding_rs::WINDOWS_1252;
use folio_format_pex::{PexFile, PexStringId, PexTextField, PexWriteError};

mod code;
mod emit;
mod parse;
#[cfg(test)]
mod tests;
mod text;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Syntax {
    #[default]
    Folio,
    Ck,
}

#[derive(Debug)]
pub struct Listing {
    /// Unicode for terminal display. Use [`Self::into_bytes`] to save an assembly file.
    pub text: String,
    /// Representation changes to expect from the official assembler.
    pub warnings: Vec<String>,
    encoded: Option<Vec<u8>>,
}

impl Listing {
    /// CK accepts non-UTF-8 source and treats literal bytes as part of the program.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> { self.encoded.unwrap_or_else(|| self.text.into_bytes()) }
}

#[derive(Debug)]
pub struct AssemblyError {
    /// One-based source line, or None for whole-file and disassembly errors.
    pub line: Option<usize>,
    pub message: String,
    cause: Option<Box<dyn Error + Send + Sync>>,
}

impl AssemblyError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            line: None,
            message: message.into(),
            cause: None,
        }
    }

    fn at(line: usize, message: impl Into<String>) -> Self {
        Self {
            line: Some(line),
            ..Self::new(message)
        }
    }

    fn because(mut self, cause: impl Error + Send + Sync + 'static) -> Self {
        self.cause = Some(Box::new(cause));
        self
    }
}

impl fmt::Display for AssemblyError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(line) = self.line {
            write!(output, "line {line}: ")?;
        }
        output.write_str(&self.message)?;
        if let Some(cause) = &self.cause {
            write!(output, ": {cause}")?;
        }
        Ok(())
    }
}

impl Error for AssemblyError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.cause.as_deref().map(|error| error as &dyn Error)
    }
}

impl From<PexWriteError> for AssemblyError {
    fn from(error: PexWriteError) -> Self {
        Self::new("cannot encode assembly as Skyrim PEX").because(error)
    }
}

type Result<T> = std::result::Result<T, AssemblyError>;

/// Render the script as standalone editable assembly.
///
/// # Errors
/// Rejects a CK listing that would change operands or cannot be expressed in CK syntax.
pub fn disassemble(file: &PexFile, syntax: Syntax) -> Result<Listing> {
    let _span =
        tracing::debug_span!("disassemble", ?syntax, objects = file.objects.len()).entered();
    emit::render(file, syntax)
}

/// Read a complete listing, keeping the original layout for [`PexFile::write_preserving`].
///
/// # Errors
/// Reports malformed directives, instructions, references and labels at the affected line.
pub fn assemble(text: &str, syntax: Syntax) -> Result<PexFile> {
    let _span = tracing::debug_span!("assemble", ?syntax, bytes = text.len()).entered();
    parse::listing(text.trim_start_matches('\u{feff}'), syntax)
}

/// Accept UTF-8 (optionally with a BOM) and CK listings containing older, byte-based text.
///
/// # Errors
/// Reports decoding or assembly errors. Folio listings always use UTF-8.
pub fn assemble_bytes(bytes: &[u8], syntax: Syntax) -> Result<PexFile> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => assemble(text, syntax),
        Err(error) if syntax == Syntax::Folio => {
            Err(AssemblyError::new("Folio assembly requires UTF-8").because(error))
        },
        Err(_) => {
            let (text, _) = WINDOWS_1252.decode_without_bom_handling(bytes);
            let mut file = assemble(&text, syntax)?;
            // The CK carries legacy strings as bytes. Keep the bytes underneath the
            // display spelling, just as the external PEX reader does.
            let mut original = Vec::new();
            for (field, value) in [
                (PexTextField::Source, file.header().source_file_name()),
                (PexTextField::User, file.header().user_name()),
                (PexTextField::Computer, file.header().computer_name()),
            ]
            .into_iter()
            .chain(
                (0u16..)
                    .zip(file.string_table())
                    .map(|(i, s)| (PexTextField::String(PexStringId::new(i)), s.as_str())),
            ) {
                if !value.is_ascii() {
                    let (bytes, _, errors) = WINDOWS_1252.encode(value);
                    if errors {
                        return Err(AssemblyError::new("unable to preserve legacy CK text"));
                    }
                    original.push((field, bytes.into_owned()));
                }
            }
            for (field, value) in original {
                file.layout.set_original_text(field, value);
            }
            Ok(file)
        },
    }
}
