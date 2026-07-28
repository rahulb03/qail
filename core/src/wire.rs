//! QAIL wire codecs for command transport.
//!
//! - Text v1 carries canonical text when it reparses exactly; v2 carries AST JSON.
//! - Binary QWB2 carries unscoped ASTs; QWB3 retains applied scope.

use crate::ast::Qail;

const CMD_TEXT_MAGIC: &str = "QAIL-CMD/1";
const CMDS_TEXT_MAGIC: &str = "QAIL-CMDS/1";
const CMD_AST_TEXT_MAGIC: &str = "QAIL-CMD/2";
const CMDS_AST_TEXT_MAGIC: &str = "QAIL-CMDS/2";
const CMD_BIN_MAGIC: [u8; 4] = *b"QWB2";
const CMD_SCOPED_BIN_MAGIC: [u8; 4] = *b"QWB3";
const CMD_BIN_LEGACY_MAGIC: [u8; 4] = *b"QWB1";

/// Maximum allowed binary AST payload size (bytes).
pub const MAX_CMD_BINARY_PAYLOAD_BYTES: usize = 64 * 1024;
const MAX_AST_DEPTH: usize = 64;
const MAX_AST_NODES: usize = 16_384;
const MAX_AST_COLLECTION_LEN: usize = 2_048;
const MAX_CMD_TEXT_BATCH_COMMANDS: usize = MAX_AST_COLLECTION_LEN;
const MAX_AST_STRING_LEN: usize = 32 * 1024;
const MAX_AST_VECTOR_LEN: usize = 8_192;
const MAX_AST_BINARY_VALUE_LEN: usize = 32 * 1024;

/// Encode one command into versioned text wire format.
///
/// Uses v1 canonical text only when it decodes back to exactly `cmd`;
/// every other command is carried as v2 AST JSON.
pub fn encode_cmd_text(cmd: &Qail) -> String {
    let (magic, payload) = match exact_text_payload(cmd) {
        Some(text) => (CMD_TEXT_MAGIC, text),
        None => (CMD_AST_TEXT_MAGIC, ast_json_payload(cmd)),
    };
    let mut out = String::with_capacity(magic.len() + payload.len() + 32);
    out.push_str(magic);
    out.push('\n');
    out.push_str(&payload.len().to_string());
    out.push('\n');
    out.push_str(&payload);
    out
}

/// Decode one command from text wire format.
///
/// Also accepts raw QAIL query text as fallback for convenience.
pub fn decode_cmd_text(input: &str) -> Result<Qail, String> {
    let bytes = input.as_bytes();
    let mut idx = 0usize;

    let Ok(magic) = read_line(bytes, &mut idx) else {
        return crate::parse(input).map_err(|e| e.to_string());
    };

    if magic != CMD_TEXT_MAGIC && magic != CMD_AST_TEXT_MAGIC {
        if magic.starts_with("QAIL-CMD/") {
            return Err(format!("unsupported command wire version: {magic}"));
        }
        return crate::parse(input).map_err(|e| e.to_string());
    }

    let len_line = read_line(bytes, &mut idx)?;
    let payload_len = parse_usize("payload length", len_line)?;
    let payload = read_exact_utf8(bytes, &mut idx, payload_len)?;
    if idx != bytes.len() {
        return Err("trailing bytes after command payload".to_string());
    }

    if magic == CMD_AST_TEXT_MAGIC {
        decode_ast_json(payload.as_bytes())
    } else {
        crate::parse(payload).map_err(|e| e.to_string())
    }
}

/// Encode multiple commands into versioned text wire format.
///
/// The batch is v1 only when every command's canonical text is exact;
/// otherwise every command is carried as v2 AST JSON.
pub fn encode_cmds_text(cmds: &[Qail]) -> String {
    let exact: Option<Vec<String>> = cmds.iter().map(exact_text_payload).collect();
    let (magic, payloads) = match exact {
        Some(texts) => (CMDS_TEXT_MAGIC, texts),
        None => (
            CMDS_AST_TEXT_MAGIC,
            cmds.iter().map(ast_json_payload).collect(),
        ),
    };
    let mut out = String::new();
    out.push_str(magic);
    out.push('\n');
    out.push_str(&cmds.len().to_string());
    out.push('\n');

    for payload in payloads {
        out.push_str(&payload.len().to_string());
        out.push('\n');
        out.push_str(&payload);
    }

    out
}

/// Decode multiple commands from text wire format.
pub fn decode_cmds_text(input: &str) -> Result<Vec<Qail>, String> {
    let bytes = input.as_bytes();
    let mut idx = 0usize;

    let magic = read_line(bytes, &mut idx)?;
    if magic != CMDS_TEXT_MAGIC && magic != CMDS_AST_TEXT_MAGIC {
        return Err(format!(
            "invalid wire magic: expected {CMDS_TEXT_MAGIC}, got {magic}"
        ));
    }

    let count_line = read_line(bytes, &mut idx)?;
    let count = parse_usize("command count", count_line)?;
    if count > MAX_CMD_TEXT_BATCH_COMMANDS {
        return Err(format!(
            "command count exceeds limit: {count} > {MAX_CMD_TEXT_BATCH_COMMANDS}"
        ));
    }
    let mut out = Vec::with_capacity(count);

    for _ in 0..count {
        let len_line = read_line(bytes, &mut idx)?;
        let payload_len = parse_usize("payload length", len_line)?;
        let payload = read_exact_utf8(bytes, &mut idx, payload_len)?;
        let cmd = if magic == CMDS_AST_TEXT_MAGIC {
            decode_ast_json(payload.as_bytes())?
        } else {
