//! Wire Protocol Red-Team Tests
//!
//! Adversarial edge cases for the PostgreSQL wire protocol encoder/decoder.
//! Covers scenarios #8 (wide tables) and #15 (binary protocol edge types).

use qail_pg::protocol::wire::{BackendMessage, FrontendMessage};

// ══════════════════════════════════════════════════════════════════════
// #8: Extremely Wide Table — 200+ columns RowDescription
// ══════════════════════════════════════════════════════════════════════

/// Build a valid RowDescription wire message with N columns.
fn build_row_description(n_columns: usize) -> Vec<u8> {
    let mut payload = Vec::new();
    // Field count (i16)
    payload.extend_from_slice(&(n_columns as i16).to_be_bytes());

    for i in 0..n_columns {
        let name = format!("col_{}\0", i);
        payload.extend_from_slice(name.as_bytes());
        // table_oid (4) + column_attr (2) + type_oid (4) + type_size (2) + type_modifier (4) + format (2) = 18
        payload.extend_from_slice(&0u32.to_be_bytes()); // table_oid
        payload.extend_from_slice(&0i16.to_be_bytes()); // column_attr
        payload.extend_from_slice(&23u32.to_be_bytes()); // type_oid (int4)
        payload.extend_from_slice(&4i16.to_be_bytes()); // type_size
        payload.extend_from_slice(&(-1i32).to_be_bytes()); // type_modifier
        payload.extend_from_slice(&0i16.to_be_bytes()); // format (text)
    }

    // Wrap in message envelope: 'T' + length
    let len = (payload.len() + 4) as i32;
    let mut msg = vec![b'T'];
    msg.extend_from_slice(&len.to_be_bytes());
    msg.extend_from_slice(&payload);
    msg
}

#[test]
fn redteam_wide_table_200_columns() {
    let msg = build_row_description(200);
    let (decoded, consumed) = BackendMessage::decode(&msg).expect("Should decode 200 columns");
    assert_eq!(consumed, msg.len());
    match decoded {
        BackendMessage::RowDescription(fields) => {
            assert_eq!(fields.len(), 200, "Must decode all 200 columns");
            assert_eq!(fields[0].name, "col_0");
            assert_eq!(fields[199].name, "col_199");
        }
        other => panic!("Expected RowDescription, got {:?}", other),
    }
}

#[test]
fn redteam_wide_table_500_columns() {
    let msg = build_row_description(500);
    let (decoded, _) = BackendMessage::decode(&msg).expect("Should decode 500 columns");
    match decoded {
        BackendMessage::RowDescription(fields) => {
            assert_eq!(fields.len(), 500, "Must decode all 500 columns");
        }
        _ => panic!("Expected RowDescription"),
    }
}

// ══════════════════════════════════════════════════════════════════════
// #15: Binary Protocol Edge Types
// ══════════════════════════════════════════════════════════════════════

/// Build a valid DataRow wire message with given column values.
fn build_data_row(columns: &[Option<&[u8]>]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&(columns.len() as i16).to_be_bytes());
    for col in columns {
        match col {
            None => payload.extend_from_slice(&(-1i32).to_be_bytes()),
            Some(data) => {
                payload.extend_from_slice(&(data.len() as i32).to_be_bytes());
                payload.extend_from_slice(data);
            }
        }
    }
    let len = (payload.len() + 4) as i32;
    let mut msg = vec![b'D'];
    msg.extend_from_slice(&len.to_be_bytes());
    msg.extend_from_slice(&payload);
    msg
}

#[test]
fn redteam_data_row_all_nulls() {
    // Array of 10 NULLs
    let nulls: Vec<Option<&[u8]>> = vec![None; 10];
    let msg = build_data_row(&nulls);
    let (decoded, _) = BackendMessage::decode(&msg).expect("Should decode 10 NULLs");
    match decoded {
        BackendMessage::DataRow(cols) => {
            assert_eq!(cols.len(), 10);
            for col in &cols {
                assert!(col.is_none(), "All columns must be NULL");
            }
        }
        _ => panic!("Expected DataRow"),
    }
}

#[test]
fn redteam_data_row_mixed_null_and_data() {
    let data = b"hello";
    let columns: Vec<Option<&[u8]>> =
        vec![Some(data), None, Some(b""), None, Some(b"\x00\x01\x02")];
    let msg = build_data_row(&columns);
    let (decoded, _) = BackendMessage::decode(&msg).expect("Should decode mixed row");
    match decoded {
        BackendMessage::DataRow(cols) => {
            assert_eq!(cols.len(), 5);
            assert_eq!(cols[0].as_deref(), Some(b"hello".as_ref()));
            assert!(cols[1].is_none());
            assert_eq!(cols[2].as_deref(), Some(b"".as_ref())); // empty but not NULL
            assert!(cols[3].is_none());
            assert_eq!(cols[4].as_deref(), Some(b"\x00\x01\x02".as_ref()));
        }
        _ => panic!("Expected DataRow"),
    }
}

#[test]
fn redteam_data_row_zero_columns() {
    let msg = build_data_row(&[]);
    let (decoded, _) = BackendMessage::decode(&msg).expect("Should decode 0-column row");
    match decoded {
        BackendMessage::DataRow(cols) => assert_eq!(cols.len(), 0),
        _ => panic!("Expected DataRow"),
    }
}

#[test]
fn redteam_empty_query_response() {
    // EmptyQueryResponse: 'I' + length(4)
