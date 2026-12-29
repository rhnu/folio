//! Keep TES4 ordinals intact, including unknown names, hash collisions and
//! repeated paths. No payload is decoded while building the inventory.
use std::{borrow::Cow, fs::File, io::Read, path::Path, sync::Arc};

use dream_archive::bsa::{
    Error,
    tes4::{Archive, Entry, EntryId, HashFields, hash_directory, hash_file},
};

use super::{Input, InputIssue, InputKind, Inventory, PEX_LIMIT, check_limit, extension};

pub(super) struct Selection {
    path: Option<String>,
    hashes: Option<(HashFields, HashFields)>,
    index: Option<usize>,
}

impl Selection {
    pub(super) fn new(
        entry: Option<&str>,
        index: Option<usize>,
        kind: InputKind,
    ) -> Result<Self, String> {
        if kind == InputKind::Assembly && (entry.is_some() || index.is_some()) {
            return Err("archive member selection requires PEX input".into());
        }
        let path = entry.map(|value| value.replace('\\', "/"));
        let mut hashes = None;
        if let Some(name) = &path {
            if !safe_path(name) || !extension(Path::new(name), "pex") {
                return Err(format!(
                    "expected a safe relative PEX member path, got {name:?}"
                ));
            }
            let (folder, file) = name.rsplit_once('/').unwrap_or(("", name));
            hashes = Some((
                hash_directory(folder.as_bytes()).0,
                hash_file(file.as_bytes()).0,
            ));
        }
        Ok(Self {
            path,
            hashes,
            index,
        })
    }

    pub(super) const fn filtered(&self) -> bool { self.path.is_some() || self.index.is_some() }

    /// A partially named archive must agree both on hashes and on any names
    /// that survived. Looking up one ordinal by hash would hide duplicate files.
    fn recover(&self, entry: &Entry) -> Option<&str> {
        let path = self.path.as_deref()?;
        let (folder, file) = path.rsplit_once('/').unwrap_or(("", path));
        if self.hashes? != (entry.folder_hash(), entry.file_hash())
            || entry.folder().is_some_and(|value| {
                !decode(value)
                    .replace('\\', "/")
                    .eq_ignore_ascii_case(folder)
            })
            || entry
                .name()
                .is_some_and(|value| !decode(value).eq_ignore_ascii_case(file))
        {
            None
        } else {
            Some(path)
        }
    }
}

fn decode(bytes: &[u8]) -> Cow<'_, str> {
    std::str::from_utf8(bytes).map_or_else(
        |_| {
            encoding_rs::WINDOWS_1252
                .decode_without_bom_handling(bytes)
                .0
        },
        Cow::Borrowed,
    )
}

/// Validate both Windows and POSIX rules independently of the host OS.
/// Directory separators are already normalized before this check.
pub(super) fn safe_path(path: &str) -> bool {
    path.split('/').all(|part| {
        if part.is_empty()
            || part.ends_with([' ', '.'])
            || part
                .chars()
                .any(|ch| ch.is_control() || "<>:\"\\|?*".contains(ch))
        {
            return false;
        }
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        !matches!(
            stem.as_str(),
            "CON" | "AUX" | "NUL" | "PRN" | "CONIN$" | "CONOUT$"
        ) && !stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|n| {
                matches!(
                    n,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
    })
}

/// The index reader reserves vectors using declared counts before validating
/// their extents. Bound those allocations before handing it a memory mapping.
pub(super) fn check_header(header: &[u8; 36]) -> Result<(), String> {
    let (fields, _) = header.as_chunks::<4>();
    if &fields[0] != b"BSA\0" {
        return Err("invalid BSA file signature".into());
    }
    let version = u32::from_le_bytes(fields[1]);
    if !matches!(version, 104 | 105) {
        return Err(format!(
            "unsupported BSA version {version}, expected 104 or 105"
        ));
    }
    let folders = u32::from_le_bytes(fields[4]);
    let files = u32::from_le_bytes(fields[5]);
    let name_bytes = u32::from_le_bytes(fields[7]);
    if folders > 100_000 || files > 1_000_000 || name_bytes > 64 * 1024 * 1024 {
        return Err("BSA index exceeds the folder, file or name table limit".into());
    }
    Ok(())
}

pub(super) fn open(path: &Path) -> Result<Archive, InputIssue> {
    let mut header = [0; 36];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::UnexpectedEof {
                InputIssue::invalid(path, "truncated BSA header")
            } else {
                InputIssue::io(path, &err)
            }
        })?;
    check_header(&header).map_err(|reason| InputIssue::invalid(path, reason))?;
    Archive::open_path(path).map_err(|err| match err {
        Error::Io(io) => InputIssue::io(path, &io),
        other => InputIssue::invalid(path, format!("cannot open BSA index: {other}")),
    })
}

pub(super) fn enumerate(
    inventory: &mut Inventory,
    path: &Path,
    relative: &Path,
    selector: &Selection,
) {
    match open(path) {
        Ok(archive) => collect(inventory, path, relative, &Arc::new(archive), selector),
        Err(issue) => inventory.issues.push(issue),
    }
}

pub(super) fn collect(
    inventory: &mut Inventory,
    path: &Path,
    relative: &Path,
    archive: &Arc<Archive>,
    selector: &Selection,
) {
    let mut unknown = 0;
    for (id, entry) in archive.entries_with_ids() {
        let index = id.index();
        if selector.index.is_some_and(|selected| selected != index) {
            continue;
        }
        let name = if let Some(raw) = entry.path() {
            let name = decode(raw).replace('\\', "/");
            if !extension(Path::new(&name), "pex")
                || selector
                    .path
                    .as_ref()
                    .is_some_and(|selected| !name.eq_ignore_ascii_case(selected))
            {
                continue;
            }
            if !safe_path(&name) {
                inventory.issues.push(InputIssue::invalid(
                    path,
                    format!("unsafe BSA member path #{index}: {name:?}"),
                ));
                continue;
            }
            name
        } else if let Some(known) = selector.recover(entry) {
            known.to_owned()
        } else {
            unknown += 1;
            continue;
        };
        inventory.inputs.push(Input {
            source_index: 0,
            path: path.into(),
            relative: relative.join(&name),
            entry: Some(name),
            entry_index: Some(index),
            kind: InputKind::Pex,
            archive: Some(Arc::clone(archive)),
        });
    }
    if unknown > 0 && selector.path.is_none() {
        inventory.issues.push(InputIssue::warning(path, format!(
            "skipped {unknown} BSA entries without complete names. Specify a known member path to search by hash"
        )));
    }
}

pub(super) fn read(input: &Input, archive: &Archive) -> Result<Vec<u8>, InputIssue> {
    let failed =
        |message: String| InputIssue::invalid(&input.path, format!("{}: {message}", input.label()));
    let id = input
        .entry_index
        .ok_or_else(|| failed("missing member index".into()))?;
    let expected = input
        .entry
        .as_deref()
        .ok_or_else(|| failed("missing member name".into()))?;
    let entry = archive
        .entry_by_id(EntryId::from_index(id))
        .ok_or_else(|| failed("BSA member is missing".into()))?;
    let same = if let Some(actual) = entry.path() {
        decode(actual).replace('\\', "/") == expected
    } else {
        Selection::new(Some(expected), Some(id), InputKind::Pex)
            .map_err(failed)?
            .recover(entry)
            .is_some()
    };
    if !same {
        return Err(failed("BSA member at this index has changed".into()));
    }
    let size = archive
        .extracted_len(entry)
        .map_err(|err| failed(err.to_string()))?;
    check_limit(&input.path, size, PEX_LIMIT).map_err(|issue| failed(issue.message))?;
    archive
        .read_entry(entry)
        .map_err(|err| failed(format!("cannot decode BSA member: {err}")))
}
