//! Decoder coverage for PostgreSQL special values: array shapes, escape-format
//! bytea, numeric infinity, time 24:00, temporal infinity, alternate
//! DateStyle output and BC dates.
//!
//! Every input here is a byte string PostgreSQL itself emits; the live
//! counterpart (`special_values_live.rs`) fetches the same values from a server.

use qail_pg::protocol::types::oid;
use qail_pg::{Date, FromPg, Numeric, Time, Timestamp};

const USEC_PER_DAY: i64 = 86_400_000_000;

fn binary_array(elem_oid: u32, dims: &[(i32, i32)], elements: &[Option<&[u8]>]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(dims.len() as i32).to_be_bytes());
    let has_null = elements.iter().any(Option::is_none);
    out.extend_from_slice(&i32::from(has_null).to_be_bytes());
    out.extend_from_slice(&elem_oid.to_be_bytes());
    for (len, lower) in dims {
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&lower.to_be_bytes());
    }
    for element in elements {
        match element {
            Some(bytes) => {
                out.extend_from_slice(&(bytes.len() as i32).to_be_bytes());
                out.extend_from_slice(bytes);
            }
            None => out.extend_from_slice(&(-1i32).to_be_bytes()),
        }
    }
    out
}

fn numeric_header(sign: u16) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&0u16.to_be_bytes()); // ndigits
    bytes.extend_from_slice(&0i16.to_be_bytes()); // weight
    bytes.extend_from_slice(&sign.to_be_bytes());
    bytes.extend_from_slice(&0u16.to_be_bytes()); // dscale
    bytes
}

fn date_text(text: &str) -> Result<Date, qail_pg::TypeError> {
    Date::from_pg(text.as_bytes(), oid::DATE, 0)
}

fn timestamp_text(text: &str) -> Result<Timestamp, qail_pg::TypeError> {
    Timestamp::from_pg(text.as_bytes(), oid::TIMESTAMP, 0)
}

// ---- E10: escape-format bytea ----

#[test]
fn bytea_escape_text_decodes_octal_and_backslash() {
    // bytea_output = 'escape' prints '\x015c41ff' as \001\\A\377.
    let bytes = Vec::<u8>::from_pg(br"\001\\A\377", oid::BYTEA, 0).unwrap();
    assert_eq!(bytes, vec![1, 92, b'A', 255]);
}

// ---- E11: binary numeric infinity ----

#[test]
fn numeric_binary_decodes_infinity_signs() {
    let pos = Numeric::from_pg(&numeric_header(0xD000), oid::NUMERIC, 1).unwrap();
    let neg = Numeric::from_pg(&numeric_header(0xF000), oid::NUMERIC, 1).unwrap();
    // Same spelling as the text result format.
    assert_eq!(pos.as_str(), "Infinity");
    assert_eq!(neg.as_str(), "-Infinity");
}

// ---- F4: time 24:00 and temporal infinity ----

#[test]
fn time_accepts_end_of_day_in_text_and_binary() {
    let text = Time::from_pg(b"24:00:00", oid::TIME, 0).unwrap();
    let binary = Time::from_pg(&USEC_PER_DAY.to_be_bytes(), oid::TIME, 1).unwrap();
    assert_eq!(text.usec, USEC_PER_DAY);
    assert_eq!(binary.usec, USEC_PER_DAY);
    assert_eq!(text.hour(), 24);
}

#[test]
fn text_infinity_matches_binary_sentinels() {
    assert_eq!(timestamp_text("infinity").unwrap().usec, i64::MAX);
    assert_eq!(timestamp_text("-infinity").unwrap().usec, i64::MIN);
    assert_eq!(date_text("infinity").unwrap().days, i32::MAX);
    assert_eq!(date_text("-infinity").unwrap().days, i32::MIN);
}

// ---- F5: DateStyle variants, BC, second-resolution offsets ----

#[test]
fn german_datestyle_decodes_unambiguous_dates() {
    let iso = date_text("2026-09-30").unwrap();
    assert_eq!(date_text("30.09.2026").unwrap(), iso);
    let iso_ts = timestamp_text("2026-09-30 14:05:06.5").unwrap();
    assert_eq!(timestamp_text("30.09.2026 14:05:06.5").unwrap(), iso_ts);
}

#[test]
fn bc_suffix_decodes_to_astronomical_year() {
    // 1 BC is astronomical year 0; 2000 years before 2000-01-01 with 485 leap days.
    assert_eq!(date_text("0001-01-01 BC").unwrap().days, -730_485);
    let ts = timestamp_text("0001-01-01 12:00:00 BC").unwrap();
    assert_eq!(ts.usec, -730_485 * USEC_PER_DAY + 12 * 3_600_000_000);
}

#[test]
fn timezone_offset_with_seconds_decodes() {
    // TimeZone 'Asia/Kolkata' prints 1900 instants with the LMT offset.
    let ts = Timestamp::from_pg(b"1900-01-01 05:21:10+05:21:10", oid::TIMESTAMPTZ, 0).unwrap();
    let utc = Timestamp::from_pg(b"1900-01-01 00:00:00+00", oid::TIMESTAMPTZ, 0).unwrap();
    assert_eq!(ts, utc);
}

#[test]
fn ambiguous_datestyles_fail_with_datestyle_error() {
    for text in ["09/30/2026", "30/09/2026", "09-30-2026"] {
        let err = date_text(text).unwrap_err().to_string();
        assert!(err.contains("DateStyle"), "{text}: {err}");
    }
    for text in [
        "09/30/2026 14:05:06.5",
        "Wed Sep 30 14:05:06.5 2026",
        "30.09.2026 17:35:06.5 IST",
    ] {
        let err = Timestamp::from_pg(text.as_bytes(), oid::TIMESTAMPTZ, 0)
            .unwrap_err()
