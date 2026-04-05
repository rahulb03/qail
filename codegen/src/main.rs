//! QAIL Codegen — Rust AST → Zig type definition generator.
//!
//! Reads Rust source files from `core/src/ast/` and generates
//! equivalent Zig struct/enum definitions in `qail-zig/src/ast/generated/`.

use std::fmt::Write;
use std::path::Path;

/// Rust → Zig type mapping.
fn map_type(ty: &str) -> String {
    // Strip outer whitespace
    let ty = ty.trim();

    // Handle Option<Box<T>> → ?*const T (not ??*const T)
    if let Some(inner) = strip_angle("Option", ty) {
        if let Some(box_inner) = strip_angle("Box", inner) {
            let mapped = map_type(box_inner);
            return format!("?*const {}", mapped);
        }
        let mapped = map_type(inner);
        // Don't double-wrap optionals
        if mapped.starts_with('?') {
            return mapped;
        }
        return format!("?{}", mapped);
    }

    // Handle Vec<T>
    if let Some(inner) = strip_angle("Vec", ty) {
        let mapped = map_type(inner);
        return format!("[]const {}", mapped);
    }

    // Handle Box<T>
    if let Some(inner) = strip_angle("Box", ty) {
        let mapped = map_type(inner);
        return format!("?*const {}", mapped);
    }

    // Handle tuples (A, B)
    if ty.starts_with('(') && ty.ends_with(')') {
        let inner = &ty[1..ty.len() - 1];
        let parts: Vec<&str> = split_top_level(inner);
        let fields: Vec<String> = parts
            .iter()
            .enumerate()
            .map(|(i, p)| format!("    f{}: {},", i, map_type(p.trim())))
            .collect();
        return format!("struct {{\n{}\n}}", fields.join("\n"));
    }

    // Strip crate:: paths AFTER generic unwrapping
    // (e.g. "crate :: ast :: Expr" → "Expr")
    if ty.contains("::") {
        let cleaned: String = ty.replace(' ', "");
        if let Some(last) = cleaned.rsplit("::").next() {
            return map_type(last);
        }
    }

    // Primitives
    match ty {
        "String" => "[]const u8".to_string(),
        "bool" => "bool".to_string(),
        "i32" => "i32".to_string(),
        "i64" => "i64".to_string(),
        "u64" => "u64".to_string(),
        "usize" => "usize".to_string(),
        "f32" => "f32".to_string(),
        "f64" => "f64".to_string(),
        "u8" => "u8".to_string(),
        "Uuid" => "[16]u8".to_string(),
        // Self-referential types
        "Qail" => "QailCmd".to_string(),
        // Known AST types — keep as-is (Zig names match)
        _ => ty.to_string(),
    }
}

/// Strip `Wrapper<inner>` and return inner.
fn strip_angle<'a>(prefix: &str, ty: &'a str) -> Option<&'a str> {
    if ty.starts_with(prefix) && ty.ends_with('>') {
        let start = prefix.len() + 1; // skip "Prefix<"
        let inner = &ty[start..ty.len() - 1];
        Some(inner.trim())
    } else {
        None
    }
}

/// Split on commas, respecting nested angle brackets.
fn split_top_level(s: &str) -> Vec<&str> {
    let mut result = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    for (i, ch) in s.char_indices() {
        match ch {
            '<' | '(' => depth += 1,
            '>' | ')' => depth -= 1,
            ',' if depth == 0 => {
                result.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    result.push(&s[start..]);
    result
}

/// Convert Rust PascalCase to Zig snake_case.
fn to_snake_case(name: &str) -> String {
    let mut result = String::new();
    for (i, ch) in name.chars().enumerate() {
        if ch.is_uppercase() {
            if i > 0 {
                result.push('_');
            }
            result.push(ch.to_lowercase().next().unwrap());
        } else {
            result.push(ch);
        }
    }
    result
}

/// Get the default value for a Zig type.
fn zig_default(zig_type: &str, field_name: &str) -> Option<String> {
    if zig_type.starts_with("?") {
        Some("null".to_string())
    } else if zig_type == "[]const u8" {
        // String fields: default to empty string
        // Exception: "table" and "name" are required identifiers, no default
        if field_name == "table" || field_name == "name" {
            None
        } else {
            Some("\"\"".to_string())
        }
    } else if zig_type.starts_with("[]const ") {
        Some("&.{}".to_string())
    } else if zig_type == "bool" {
        Some("false".to_string())
    } else {
        None
    }
}

// ============================================================================
// Parsing (custom, syn-free)
// ============================================================================

/// A parsed Rust enum.
struct RustEnum {
    name: String,
    doc: String,
    variants: Vec<EnumVariant>,
}

struct EnumVariant {
    name: String,
    doc: String,
    fields: Vec<StructField>,
}

/// A parsed Rust struct.
struct RustStruct {
    name: String,
    doc: String,
    fields: Vec<StructField>,
}

struct StructField {
    name: String,
    doc: String,
    ty: String,
}

/// Parse a single Rust source file and extract enums & structs.
fn parse_file(path: &Path) -> (Vec<RustEnum>, Vec<RustStruct>) {
    let source = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("Cannot read {}: {}", path.display(), e));
    let mut enums = Vec::new();
    let mut structs = Vec::new();

    let mut pos = 0usize;
    let mut brace_depth = 0i32;
    let mut pending_doc: Vec<String> = Vec::new();

    while pos < source.len() {
        let line_end = source[pos..]
            .find('\n')
            .map(|off| pos + off)
            .unwrap_or(source.len());
        let line = &source[pos..line_end];
        let trimmed = line.trim_start();

        if brace_depth == 0 {
            if let Some(doc_line) = trimmed.strip_prefix("///") {
                pending_doc.push(doc_line.trim().to_string());
                pos = next_line_start(&source, line_end);
                continue;
            }

            if trimmed.starts_with("#[") {
                pos = next_line_start(&source, line_end);
                continue;
            }

            if trimmed.is_empty() {
                pending_doc.clear();
                pos = next_line_start(&source, line_end);
                continue;
            }

            let kind = if trimmed.starts_with("pub enum ") {
                Some(ItemKind::Enum)
            } else if trimmed.starts_with("pub struct ") {
                Some(ItemKind::Struct)
            } else {
                None
            };

            if let Some(kind) = kind {
                let item_start = pos + (line.len() - trimmed.len());
                let doc = join_doc_lines(&pending_doc);
                pending_doc.clear();
                let parsed = parse_pub_item(&source, item_start, kind, doc).unwrap_or_else(|| {
                    panic!("Cannot parse item at {}:{}", path.display(), item_start)
                });
                let parsed_end = parsed.end_idx;

                match parsed.kind {
                    ItemKind::Enum => enums.push(parse_enum_item(parsed)),
                    ItemKind::Struct => structs.push(parse_struct_item(parsed)),
                }

                pos = next_line_start(&source, parsed_end);
                brace_depth = 0;
                continue;
            }

            pending_doc.clear();
        }

