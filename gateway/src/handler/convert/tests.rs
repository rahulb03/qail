use super::*;

#[test]
fn typed_bool_oid_16() {
    assert_eq!(text_to_json_typed("t", 16), serde_json::Value::Bool(true));
    assert_eq!(
        text_to_json_typed("true", 16),
        serde_json::Value::Bool(true)
    );
    assert_eq!(
        text_to_json_typed("TRUE", 16),
        serde_json::Value::Bool(true)
    );
    assert_eq!(text_to_json_typed("f", 16), serde_json::Value::Bool(false));
    assert_eq!(
        text_to_json_typed("false", 16),
        serde_json::Value::Bool(false)
    );
    assert_eq!(
        text_to_json_typed("not_bool", 16),
        serde_json::json!("not_bool")
    );
}

#[test]
fn typed_int_oid_23() {
    assert_eq!(text_to_json_typed("42", 23), serde_json::json!(42));
    assert_eq!(text_to_json_typed("-1", 23), serde_json::json!(-1));
    assert_eq!(text_to_json_typed("0", 23), serde_json::json!(0));
    assert_eq!(
        text_to_json_typed("not_a_number", 23),
        serde_json::json!("not_a_number")
    );
}

#[test]
fn typed_bigint_oid_20() {
    assert_eq!(
        text_to_json_typed("9223372036854775807", 20),
        serde_json::json!(9223372036854775807_i64)
    );
}

#[test]
fn typed_float_oid_701() {
    assert_eq!(text_to_json_typed("2.72", 701), serde_json::json!(2.72));
    assert_eq!(text_to_json_typed("0.0", 701), serde_json::json!(0.0));
    assert_eq!(text_to_json_typed("NaN", 701), serde_json::json!("NaN"));
}

#[test]
fn typed_numeric_oid_1700() {
    assert_eq!(text_to_json_typed("100", 1700), serde_json::json!(100));
    assert_eq!(text_to_json_typed("100.00", 1700), serde_json::json!(100));
    assert_eq!(text_to_json_typed("99.95", 1700), serde_json::json!(99.95));
    assert_eq!(
        text_to_json_typed("9007199254740993.25", 1700),
        serde_json::json!("9007199254740993.25")
    );
    assert_eq!(
        text_to_json_typed("9223372036854775808", 1700),
        serde_json::json!("9223372036854775808")
    );
    assert_eq!(
        text_to_json_typed("1e999", 1700),
        serde_json::json!("1e999")
    );
}

#[test]
fn binary_numeric_oid_1700_preserves_fractional_value() {
    let bytes = [
        0x00, 0x02, // ndigits
        0x00, 0x00, // weight
        0x00, 0x00, // sign
        0x00, 0x02, // dscale
        0x00, 0x63, // 99
        0x25, 0x1c, // 9500
    ];

    assert_eq!(
        bytes_to_json_typed(&bytes, qail_pg::protocol::types::oid::NUMERIC, 1),
        serde_json::json!(99.95)
    );
}

#[test]
fn binary_special_values_match_text_spelling() {
    use qail_pg::protocol::types::oid;

    let numeric = |sign: u16| {
        let mut bytes = vec![0, 0, 0, 0];
        bytes.extend_from_slice(&sign.to_be_bytes());
        bytes.extend_from_slice(&[0, 0]);
        bytes
    };
    assert_eq!(
        bytes_to_json_typed(&numeric(0xD000), oid::NUMERIC, 1),
        serde_json::json!("Infinity")
    );
    assert_eq!(
        bytes_to_json_typed(&numeric(0xF000), oid::NUMERIC, 1),
        serde_json::json!("-Infinity")
    );
    assert_eq!(
        bytes_to_json_typed(&i64::MAX.to_be_bytes(), oid::TIMESTAMPTZ, 1),
        serde_json::json!("infinity")
    );
    assert_eq!(
