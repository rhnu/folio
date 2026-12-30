use super::*;

#[test]
fn manifest_ranges_follow_the_negotiated_encoding_and_ignore_bom() {
    let prefix = "# 🦆\r\nname = \"例";
    let text = format!("\u{feff}{prefix}x\"");
    let span = prefix.len()..prefix.len() + 1;
    let utf16 = manifest_range(&text, span.clone(), PositionEncoding::Utf16).unwrap();
    let utf8 = manifest_range(&text, span, PositionEncoding::Utf8).unwrap();
    assert_eq!(utf16.start.line, 1);
    assert_eq!(utf16.start.character, 9);
    assert_eq!(utf8.start.character, 11);
    assert_eq!(utf8.end.character, 12);
    assert!(manifest_range(&text, 0..text.len() + 1, PositionEncoding::Utf8).is_none());
}
