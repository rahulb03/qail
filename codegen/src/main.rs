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
