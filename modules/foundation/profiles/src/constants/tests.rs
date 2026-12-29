use super::*;

#[test]
fn direct_negation_uses_signed_magnitude_even_for_unsigned_bit_patterns() {
    for (text, expected) in [
        ("0", Some(0)),
        ("2147483647", Some(-i32::MAX)),
        ("2147483648", Some(i32::MIN)),
        ("0x80000000", Some(i32::MIN)),
        ("2147483649", None),
        ("0xffffffff", None),
        ("-1", None),
        ("1+2", None),
        ("True", None),
    ] {
        assert_eq!(Constant::from(text).negated_integer(), expected, "{text}");
    }
}

#[test]
fn a_single_token_retains_its_spelling_and_checked_value() {
    for (text, value) in [
        ("true", ConstantValue::Bool(true)),
        ("False", ConstantValue::Bool(false)),
        ("None", ConstantValue::None),
        ("0xFFFFFFFF", ConstantValue::Int(-1)),
        ("-2147483648", ConstantValue::Int(i32::MIN)),
        ("-0.0", ConstantValue::FloatBits((-0f32).to_bits())),
        (r#""雪\t!""#, ConstantValue::String("雪\t!".into())),
    ] {
        let constant = Constant::from(text);
        assert_eq!(constant.spelling(), text);
        assert_eq!(constant.value(), Some(&value));
    }
}

#[test]
fn token_decoding_cannot_consume_a_second_literal_or_skip_trivia() {
    for text in [
        "1 2",
        "- 2",
        "-\n2",
        "1 + 2",
        "1 ; trailing",
        "1.0e3",
        ".5",
        "1.",
        "+1.2",
        "4294967295",
        "0x100000000",
        "-0xFFFFFFFF",
        r#""bad\q""#,
        r#""a" "b""#,
    ] {
        assert_eq!(Constant::from(text).value(), None, "{text}");
    }
}
