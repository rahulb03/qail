use axum::{extract::State, response::IntoResponse};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::GatewayState;
use crate::auth::authenticate_request;
use crate::middleware::ApiError;
use crate::schema::GatewayTable;

use super::types::{pg_type_to_ts, to_pascal_case};

fn ts_string_literal(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => out.push_str(&format!("\\u{{{:x}}}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn is_ts_identifier_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_' || ch == '$'
}

fn is_ts_identifier_part(ch: char) -> bool {
    is_ts_identifier_start(ch) || ch.is_ascii_digit()
}

fn is_ts_reserved_word(value: &str) -> bool {
    matches!(
        value,
        "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "debugger"
            | "default"
            | "delete"
            | "do"
            | "else"
            | "enum"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "import"
            | "in"
            | "instanceof"
            | "new"
            | "null"
            | "return"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "var"
            | "void"
            | "while"
            | "with"
            | "as"
            | "implements"
            | "interface"
            | "let"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "static"
            | "yield"
            | "any"
            | "boolean"
            | "constructor"
            | "declare"
            | "get"
            | "module"
            | "require"
            | "number"
            | "set"
            | "string"
            | "symbol"
            | "type"
            | "from"
            | "of"
    )
}

fn sanitize_interface_base(table_name: &str) -> String {
    let pascal = to_pascal_case(table_name);
    let mut out = String::with_capacity(pascal.len().max(5));
    let mut capitalize_next = false;

    for ch in pascal.chars() {
        if is_ts_identifier_part(ch) {
            if out.is_empty() && !is_ts_identifier_start(ch) {
                out.push('T');
            }
            if capitalize_next {
                for upper in ch.to_uppercase() {
                    out.push(upper);
                }
                capitalize_next = false;
            } else {
                out.push(ch);
            }
        } else {
            capitalize_next = true;
        }
    }

    if out.is_empty() {
        out.push_str("Table");
    }
    if is_ts_reserved_word(&out) {
        out.push_str("Table");
    }
    out
}

fn table_interface_names(table_names: &[&String]) -> HashMap<String, String> {
    let mut used = HashSet::with_capacity(table_names.len());
    let mut names = HashMap::with_capacity(table_names.len());

    for table_name in table_names {
        let base = sanitize_interface_base(table_name);
        let mut candidate = base.clone();
        let mut suffix = 2usize;
        while used.contains(&candidate) {
            candidate = format!("{}{}", base, suffix);
            suffix += 1;
        }
        used.insert(candidate.clone());
        names.insert((*table_name).clone(), candidate);
    }

    names
}

fn generate_typescript_types(tables: &HashMap<String, GatewayTable>) -> String {
    let mut output = String::with_capacity(4096);
