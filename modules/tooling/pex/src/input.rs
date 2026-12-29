//! Read-only PEX and assembly inputs. A physical path and an optional archive
//! ordinal identify a source. Identical script names never imply precedence.
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use dream_archive::bsa::tes4::Archive;

mod bsa;

const PEX_LIMIT: u64 = 64 * 1024 * 1024;
const ASSEMBLY_LIMIT: u64 = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputKind {
    Pex,
    Assembly,
}

/// One failure or warning that does not invalidate the other discovered inputs.
#[derive(Clone, Debug)]
pub struct InputIssue {
    pub path: PathBuf,
    pub message: String,
    pub warning: bool,
    pub io: bool,
}

impl InputIssue {
    fn invalid(path: &Path, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
            warning: false,
            io: false,
        }
    }

    fn warning(path: &Path, message: impl Into<String>) -> Self {
        Self {
            warning: true,
            ..Self::invalid(path, message)
        }
    }

    fn io(path: &Path, error: &io::Error) -> Self {
        Self {
            io: true,
            ..Self::invalid(path, error.to_string())
        }
    }
}

#[derive(Default, Debug)]
pub struct Inventory {
    pub inputs: Vec<Input>,
    pub issues: Vec<InputIssue>,
}

#[derive(Clone, Debug)]
pub struct Input {
    /// Zero-based position of the requested root. Repeated roots stay distinct.
    pub source_index: usize,
    pub path: PathBuf,
    /// The archive member spelling, using forward slashes.
    pub entry: Option<String>,
    /// Zero-based index in the original archive, including non-PEX members.
    pub entry_index: Option<usize>,
    /// Relative to the supplied directory, or the physical basename for a
    /// single input. For archives this includes both archive and member.
    pub relative: PathBuf,
    kind: InputKind,
    archive: Option<Arc<Archive>>,
}

impl Input {
    pub fn label(&self) -> String {
        match (&self.entry, self.entry_index) {
            (Some(name), Some(index)) => format!("{}!{name}#{index}", self.path.display()),
            _ => self.path.display().to_string(),
        }
    }

    /// Read only this member, sharing the immutable archive index for the batch.
    ///
    /// # Errors
    /// Returns an input issue for inaccessible, corrupt or oversized members.
    pub fn read(&self) -> Result<Vec<u8>, InputIssue> {
        match &self.archive {
            Some(archive) => bsa::read(self, archive),
            None => self.read_file(),
        }
    }

    /// Reopen the physical source and verify archive member identity before a
    /// caller checks its digest. Never reuse the batch's memory mapping here.
    ///
    /// # Errors
    /// Also rejects a missing or renamed archive member at the original ordinal.
    pub fn fresh_read(&self) -> Result<Vec<u8>, InputIssue> {
        let metadata =
            fs::symlink_metadata(&self.path).map_err(|err| InputIssue::io(&self.path, &err))?;
        if is_link(&metadata) || !metadata.is_file() {
            return Err(InputIssue::invalid(
                &self.path,
                "source is no longer a regular file",
            ));
        }
        if self.archive.is_some() {
            bsa::read(self, &bsa::open(&self.path)?)
        } else {
            self.read_file()
        }
    }

    fn read_file(&self) -> Result<Vec<u8>, InputIssue> {
        let limit = match self.kind {
            InputKind::Pex => PEX_LIMIT,
            InputKind::Assembly => ASSEMBLY_LIMIT,
        };
        let file = File::open(&self.path).map_err(|err| InputIssue::io(&self.path, &err))?;
        let mut bytes = Vec::new();
        let size = file
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|err| InputIssue::io(&self.path, &err))?;
        check_limit(&self.path, size as u64, limit)?;
        Ok(bytes)
    }
}

fn check_limit(path: &Path, size: u64, limit: u64) -> Result<(), InputIssue> {
    if size > limit {
        Err(InputIssue::invalid(
            path,
            format!("input exceeds the {limit}-byte limit"),
        ))
    } else {
        Ok(())
    }
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Directory junctions are reparse points but may not be symbolic links.
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.is_symlink()
}

fn extension(path: &Path, expected: &str) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(expected))
}

/// Enumerate input sources without extracting any member or resolving a mod order.
/// An entry selection applies to archives only. Every occurrence keeps its source.
#[tracing::instrument(skip_all, fields(phase = "pex.discover", roots = paths.len(), ?kind))]
pub fn discover(
    paths: &[PathBuf],
    kind: InputKind,
    entry: Option<&str>,
    entry_index: Option<usize>,
) -> Inventory {
    let mut inventory = Inventory::default();
    let selector = match bsa::Selection::new(entry, entry_index, kind) {
        Ok(selection) => selection,
        Err(reason) => {
            inventory.issues.push(InputIssue::invalid(
                paths.first().map_or(Path::new(""), PathBuf::as_path),
                reason,
            ));
            return inventory;
        },
    };
    for (index, path) in paths.iter().enumerate() {
        let start = inventory.inputs.len();
        let issues = inventory.issues.len();
        inventory.walk(path, kind, &selector);
        if start == inventory.inputs.len()
            && inventory.issues[issues..].iter().all(|issue| issue.warning)
        {
            let reason = if selector.filtered() {
                "no BSA member matches the requested path and index"
            } else {
                "no matching input files"
            };
            inventory.issues.push(InputIssue::invalid(path, reason));
        }
        for input in &mut inventory.inputs[start..] {
            input.source_index = index;
        }
    }
    inventory.sort();
    tracing::info!(
        inputs = inventory.inputs.len(),
        issues = inventory.issues.len(),
        "enumerated Papyrus inputs"
    );
    inventory
}

impl Inventory {
    fn walk(&mut self, root: &Path, kind: InputKind, selector: &bsa::Selection) {
        let mut pending = vec![root.to_owned()];
        while let Some(path) = pending.pop() {
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(err) => {
                    self.issues.push(InputIssue::io(&path, &err));
                    continue;
                },
            };
            if is_link(&metadata) {
                self.issues
                    .push(InputIssue::warning(&path, "skipped link or reparse point"));
            } else if metadata.is_dir() {
                match fs::read_dir(&path) {
                    Err(err) => self.issues.push(InputIssue::io(&path, &err)),
                    Ok(entries) => {
                        for entry in entries {
                            match entry {
                                Ok(child) => pending.push(child.path()),
                                Err(err) => self.issues.push(InputIssue::io(&path, &err)),
                            }
                        }
                    },
                }
            } else if metadata.is_file() {
                self.include(root, path, kind, selector);
            } else if path == root {
                self.issues.push(InputIssue::invalid(
                    &path,
                    "input is not a regular file or directory",
                ));
            }
        }
    }

    fn include(&mut self, root: &Path, path: PathBuf, kind: InputKind, selector: &bsa::Selection) {
        let relative = if path == root {
            PathBuf::from(path.file_name().expect("a regular file has a basename"))
        } else {
            path.strip_prefix(root)
                .expect("discovered under root")
                .to_owned()
        };
        if kind == InputKind::Pex && extension(&path, "bsa") {
            bsa::enumerate(self, &path, &relative, selector);
            return;
        }
        if selector.filtered() {
            return;
        }
        let wanted = match kind {
            InputKind::Pex => extension(&path, "pex"),
            InputKind::Assembly => extension(&path, "pas") || extension(&path, "fpas"),
        };
        if wanted {
            self.inputs.push(Input {
                source_index: 0,
                path,
                relative,
                kind,
                archive: None,
                entry: None,
                entry_index: None,
            });
        } else if path == root {
            self.issues.push(InputIssue::invalid(
                &path,
                match kind {
                    InputKind::Pex => "expected a .pex file, .bsa archive or directory",
                    InputKind::Assembly => "expected a .pas or .fpas file or directory",
                },
            ));
        }
    }

    fn sort(&mut self) {
        self.inputs.sort_by(|a, b| {
            (a.source_index, &a.path, &a.entry, a.entry_index).cmp(&(
                b.source_index,
                &b.path,
                &b.entry,
                b.entry_index,
            ))
        });
        self.issues
            .sort_by(|a, b| (&a.path, &a.message).cmp(&(&b.path, &b.message)));
    }
}

#[cfg(test)]
mod tests;
