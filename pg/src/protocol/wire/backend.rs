//! BackendMessage decoder — server-to-client wire format.

use super::types::*;

/// Maximum backend frame length accepted by the decoder.
///
/// Mirrors driver-side guards to keep standalone `BackendMessage::decode`
/// usage fail-closed against oversized frames.
pub(crate) const MAX_BACKEND_FRAME_LEN: usize = 64 * 1024 * 1024;

fn decode_utf8(bytes: &[u8], context: &str) -> Result<String, String> {
    std::str::from_utf8(bytes)
        .map(str::to_string)
        .map_err(|e| format!("{} is not valid UTF-8: {}", context, e))
}

impl BackendMessage {
    /// Decode a message from wire bytes.
    pub fn decode(buf: &[u8]) -> Result<(Self, usize), String> {
        if buf.len() < 5 {
            return Err("Buffer too short".to_string());
        }

        let msg_type = buf[0];
        let len = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;

        // PG protocol: length includes itself (4 bytes), so minimum valid length is 4.
        // Anything less is a malformed message.
        if len < 4 {
            return Err(format!("Invalid message length: {} (minimum is 4)", len));
        }
        if len > MAX_BACKEND_FRAME_LEN {
            return Err(format!(
                "Message too large: {} bytes (max {})",
                len, MAX_BACKEND_FRAME_LEN
            ));
        }

        let frame_len = len
            .checked_add(1)
            .ok_or_else(|| "Message length overflow".to_string())?;

        if buf.len() < frame_len {
            return Err("Incomplete message".to_string());
        }

        let payload = &buf[5..frame_len];

        let message = match msg_type {
            b'R' => Self::decode_auth(payload)?,
            b'S' => Self::decode_parameter_status(payload)?,
            b'K' => Self::decode_backend_key(payload)?,
            b'v' => Self::decode_negotiate_protocol_version(payload)?,
            b'Z' => Self::decode_ready_for_query(payload)?,
            b'T' => Self::decode_row_description(payload)?,
            b'D' => Self::decode_data_row(payload)?,
            b'C' => Self::decode_command_complete(payload)?,
            b'E' => Self::decode_error_response(payload)?,
            b'1' => {
                if !payload.is_empty() {
                    return Err("ParseComplete must have empty payload".to_string());
                }
                BackendMessage::ParseComplete
            }
            b'2' => {
                if !payload.is_empty() {
                    return Err("BindComplete must have empty payload".to_string());
                }
                BackendMessage::BindComplete
            }
            b'3' => {
                if !payload.is_empty() {
                    return Err("CloseComplete must have empty payload".to_string());
                }
                BackendMessage::CloseComplete
            }
            b'n' => {
                if !payload.is_empty() {
                    return Err("NoData must have empty payload".to_string());
                }
                BackendMessage::NoData
            }
            b's' => {
                if !payload.is_empty() {
                    return Err("PortalSuspended must have empty payload".to_string());
                }
                BackendMessage::PortalSuspended
            }
            b't' => Self::decode_parameter_description(payload)?,
            b'G' => Self::decode_copy_in_response(payload)?,
            b'H' => Self::decode_copy_out_response(payload)?,
            b'W' => Self::decode_copy_both_response(payload)?,
            b'd' => BackendMessage::CopyData(payload.to_vec()),
            b'c' => {
                if !payload.is_empty() {
                    return Err("CopyDone must have empty payload".to_string());
                }
                BackendMessage::CopyDone
            }
            b'A' => Self::decode_notification_response(payload)?,
            b'I' => {
                if !payload.is_empty() {
                    return Err("EmptyQueryResponse must have empty payload".to_string());
                }
                BackendMessage::EmptyQueryResponse
            }
