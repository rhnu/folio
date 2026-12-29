use super::LineIndex;

#[test]
fn mixed_line_endings_preserve_byte_boundaries_and_trailing_empty_lines() {
    let text = "雪\r🦊\r\nX\n\r";
    let index = LineIndex::new(text);
    assert_eq!(index.line_count(), 5);
    for (byte, line, column) in [
        (0, 0, 0),
        (3, 0, 3),
        (4, 1, 0),
        (8, 1, 4),
        (9, 1, 5),
        (10, 2, 0),
        (11, 2, 1),
        (12, 3, 0),
        (13, 4, 0),
    ] {
        assert_eq!(super::line_col(text, byte), Some((line, column)));
        assert_eq!(index.line_col(byte), Some((line, column)));
        assert_eq!(index.offset(line, column), Some(byte));
    }
    for byte in [1, 5, 14] {
        assert_eq!(super::line_col(text, byte), None);
        assert_eq!(index.line_col(byte), None);
    }
    assert_eq!(index.offset(0, 4), None);
    assert_eq!(index.offset(1, 6), None);
}

#[test]
fn positions_keep_crlf_and_utf8_byte_offsets() {
    let text = "a\r\n雪\n";
    let index = LineIndex::new(text);
    assert_eq!(index.line_count(), 3);
    assert_eq!(index.line_col(3), Some((1, 0)));
    assert_eq!(index.line_col(6), Some((1, 3)));
    assert_eq!(index.line_col(4), None);
    assert_eq!(index.offset(1, 3), Some(6));
    assert_eq!(index.offset(1, 1), None);
    assert_eq!(index.offset(0, 3), None);
    assert_eq!(index.line_col(text.len()), Some((2, 0)));
    assert_eq!(index.offset(2, 0), Some(text.len()));
    assert_eq!(index.offset(2, 1), None);
}

#[test]
fn non_bmp_boundaries_are_byte_based() {
    let index = LineIndex::new("🦊x");
    assert_eq!(index.line_col(4), Some((0, 4)));
    assert_eq!(index.line_col(2), None);
    assert_eq!(index.offset(0, 4), Some(4));
    assert_eq!(index.offset(0, 2), None);
    assert_eq!(index.offset(1, 0), None);
}
