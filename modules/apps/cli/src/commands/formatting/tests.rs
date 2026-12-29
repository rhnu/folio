use super::Change;

#[test]
fn original_and_formatted_bytes_preserve_exactly_one_existing_bom() {
    let change = Change::new("a.psc".into(), "text".into(), "text\n".into(), true);
    assert!(change.matches(b"\xef\xbb\xbftext"));
    assert!(!change.matches(b"text"));
    assert!(!change.matches(b"\xef\xbb\xbfnew text"));
    let mut bytes = Vec::new();
    change.write_candidate(&mut bytes).unwrap();
    assert_eq!(bytes, b"\xef\xbb\xbftext\n");
}

#[test]
fn adding_a_bom_is_a_concurrent_change_to_a_plain_source() {
    let change = Change::new("a.psc".into(), "text".into(), "text\n".into(), false);
    assert!(!change.matches(b"\xef\xbb\xbftext"));
    assert!(change.matches(b"text"));
    let mut bytes = Vec::new();
    change.write_candidate(&mut bytes).unwrap();
    assert_eq!(bytes, b"text\n");
}
