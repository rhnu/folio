//! All fixtures live in memory, including compressed member payloads.
use dream_archive::bsa::tes4::{Builder, NameMode};

use super::*;

fn selection(path: Option<&str>, index: Option<usize>) -> bsa::Selection {
    bsa::Selection::new(path, index, InputKind::Pex).unwrap()
}

fn collect(archive: &Arc<Archive>, selector: &bsa::Selection) -> Inventory {
    let mut inventory = Inventory::default();
    let path = Path::new("Data/Test.bsa");
    bsa::collect(
        &mut inventory,
        path,
        Path::new("Test.bsa"),
        archive,
        selector,
    );
    inventory.sort();
    inventory
}

fn example(mut builder: Builder, mode: NameMode) -> Vec<u8> {
    builder.set_name_mode(mode).set_compressed(true);
    builder.add_bytes("scripts/test.pex", b"abc").unwrap();
    builder.add_bytes("scripts/next.pex", b"xyz").unwrap();
    builder.add_bytes("other.dat", b"other").unwrap();
    builder.to_vec().unwrap()
}

#[test]
fn source_identity_includes_the_physical_archive_and_original_ordinal() {
    for builder in [Builder::skyrim_le(), Builder::skyrim_se()] {
        let bytes = example(builder, NameMode::Embedded);
        let archive = Arc::new(Archive::from_vec(bytes).unwrap());
        let selector = selection(None, None);
        let mut inventory = collect(&archive, &selector);
        let path = Path::new("Additional/Test.bsa");
        bsa::collect(
            &mut inventory,
            path,
            Path::new("Test.bsa"),
            &archive,
            &selector,
        );
        inventory.sort();
        assert!(inventory.issues.is_empty());
        assert_eq!(inventory.inputs.len(), 4);
        let first = &inventory.inputs[0];
        assert_eq!(first.path, path);
        assert_eq!(first.relative, Path::new("Test.bsa/scripts/next.pex"));
        assert_eq!(first.read().unwrap(), b"xyz");
        let index = first.entry_index.unwrap();
        assert_eq!(
            archive.entries()[index].file_hash(),
            dream_archive::bsa::tes4::hash_file(b"next.pex").0
        );
        assert_ne!(first.label(), inventory.inputs[2].label());
        let single = collect(&archive, &selection(None, Some(index)));
        assert_eq!(single.inputs.len(), 1);
        assert_eq!(single.inputs[0].read().unwrap(), b"xyz");
    }
}

#[test]
fn a_known_path_resolves_an_unnamed_member_without_claiming_the_other_hashes() {
    let bytes = example(Builder::skyrim_se(), NameMode::HashOnly);
    let archive = Arc::new(Archive::from_vec(bytes).unwrap());
    let unknown = collect(&archive, &selection(None, None));
    assert!(unknown.inputs.is_empty());
    assert!(
        unknown
            .issues
            .iter()
            .any(|issue| issue.warning && issue.message.contains('3'))
    );
    let selected = collect(&archive, &selection(Some(r"Scripts\TEST.PEX"), None));
    assert_eq!(selected.inputs.len(), 1);
    assert_eq!(selected.inputs[0].read().unwrap(), b"abc");
}

#[test]
fn a_corrupt_payload_or_oversized_claim_does_not_prevent_reading_a_sibling() {
    let data = example(Builder::skyrim_se(), NameMode::Strings);
    let archive = Archive::from_slice(&data).unwrap();
    let record = archive.get(b"scripts/test.pex").unwrap().file();
    let start = record.data_offset as usize;
    for offset in [start, start + 4] {
        let mut damaged = data.clone();
        damaged[offset..offset + 4].fill(255);
        let archive = Arc::new(Archive::from_vec(damaged).unwrap());
        let result = collect(&archive, &selection(None, None));
        assert_eq!(result.inputs.len(), 2);
        assert_eq!(result.inputs[0].read().unwrap(), b"xyz");
        assert!(!result.inputs[1].read().unwrap_err().io);
    }
}

#[test]
fn duplicate_member_paths_are_selected_independently() {
    let mut bytes = example(Builder::skyrim_se(), NameMode::Strings);
    let position = bytes
        .windows(8)
        .position(|value| value == b"test.pex")
        .unwrap();
    bytes[position..position + 8].copy_from_slice(b"next.pex");
    let archive = Arc::new(Archive::from_vec(bytes).unwrap());
    let both = collect(&archive, &selection(Some("Scripts/NEXT.pex"), None));
    assert_eq!(both.inputs.len(), 2);
    assert_ne!(both.inputs[0].entry_index, both.inputs[1].entry_index);
    assert_ne!(
        both.inputs[0].read().unwrap(),
        both.inputs[1].read().unwrap()
    );
}

#[test]
fn archive_names_cannot_escape_into_absolute_or_windows_device_paths() {
    for path in [
        "../a.pex",
        r"scripts\..\a.pex",
        r"C:\a.pex",
        "/a.pex",
        r"\\server\share\a.pex",
        "a//b.pex",
        "aux.pex",
        "a/COM1.pex",
        "a:stream.pex",
        "a./b.pex",
        "b /test.pex",
        "a/\u{0}.pex",
        "b.pas",
    ] {
        assert!(
            bsa::Selection::new(Some(path), None, InputKind::Pex).is_err(),
            "{path:?}"
        );
    }
    let mut bytes = example(Builder::skyrim_le(), NameMode::Strings);
    let position = bytes
        .windows(8)
        .position(|value| value == b"test.pex")
        .unwrap();
    bytes[position..position + 8].copy_from_slice(b"../a.pex");
    let archive = Arc::new(Archive::from_vec(bytes).unwrap());
    let inventory = collect(&archive, &selection(None, None));
    assert_eq!(inventory.inputs.len(), 1);
    assert!(
        inventory
            .issues
            .iter()
            .any(|issue| !issue.warning && !issue.io)
    );
}

#[test]
fn header_limits_apply_before_index_allocation() {
    let mut header = [0; 36];
    header[..4].copy_from_slice(b"BSA\0");
    header[4] = 103;
    assert!(bsa::check_header(&header).is_err());
    for version in [104, 105] {
        header[4] = version;
        assert!(bsa::check_header(&header).is_ok());
        for offset in [16, 20, 28] {
            let mut invalid = header;
            invalid[offset..offset + 4].fill(255);
            assert!(bsa::check_header(&invalid).is_err());
        }
    }
}
