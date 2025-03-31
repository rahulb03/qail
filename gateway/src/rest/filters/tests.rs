use super::*;

#[test]
fn test_parse_filters_basic() {
    let filters = parse_filters("name.eq=John&age.gte=18");
    assert_eq!(filters.len(), 2);
    assert_eq!(filters[0].0, "name");
    assert!(matches!(filters[0].1, Operator::Eq));
    assert_eq!(filters[1].0, "age");
    assert!(matches!(filters[1].1, Operator::Gte));
}

#[test]
fn test_parse_filters_distinguishes_ilike_and_fuzzy() {
    let filters = parse_filters("name.ilike=*ferry*&name.not_ilike=*bar*&name=fuzzy.ferry");
    assert_eq!(filters.len(), 3);

    assert_eq!(filters[0].0, "name");
    assert!(matches!(filters[0].1, Operator::ILike));
    assert_eq!(filters[0].2, QailValue::String("%ferry%".to_string()));

    assert_eq!(filters[1].0, "name");
    assert!(matches!(filters[1].1, Operator::NotILike));
    assert_eq!(filters[1].2, QailValue::String("%bar%".to_string()));

    assert_eq!(filters[2].0, "name");
    assert!(matches!(filters[2].1, Operator::Fuzzy));
    assert_eq!(filters[2].2, QailValue::String("ferry".to_string()));
}

#[test]
fn test_parse_identifier_csv_accepts_documented_format() {
    let cols = parse_identifier_csv("name, description ,name").expect("valid CSV identifiers");
    assert_eq!(cols, vec!["name", "description"]);
}

#[test]
fn test_parse_identifier_csv_rejects_invalid_entries() {
    assert!(parse_identifier_csv("").is_err());
    assert!(parse_identifier_csv("name,").is_err());
    assert!(parse_identifier_csv("name,bad-col").is_err());
}

#[test]
fn test_parse_identifier_csv_rejects_oversized_lists() {
    let input = (0..129)
        .map(|i| format!("col_{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let err = parse_identifier_csv(&input).unwrap_err();

    assert!(err.contains("more than 128 entries"));
}

#[test]
fn test_parse_select_columns_rejects_fail_open_projection() {
    assert_eq!(
        parse_select_columns("id, name").unwrap(),
        vec!["id".to_string(), "name".to_string()]
    );
    assert_eq!(parse_select_columns("*").unwrap(), vec!["*".to_string()]);
    assert!(parse_select_columns("password-hash").is_err());
    assert!(parse_select_columns("id,").is_err());
    assert!(parse_select_columns("*,id").is_err());
}

#[test]
fn test_parse_select_columns_rejects_oversized_projection() {
    let input = (0..129)
        .map(|i| format!("col_{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let err = parse_select_columns(&input).unwrap_err();

    assert!(err.contains("more than 128 columns"));
}

#[test]
fn test_parse_expand_relations_rejects_fail_open_inputs() {
    let (flat, nested) =
        parse_expand_relations("users,nested:items,users,nested:items", 3).unwrap();
    assert_eq!(flat, vec!["users"]);
    assert_eq!(nested, vec!["items"]);

    assert!(parse_expand_relations("", 3).is_err());
    assert!(parse_expand_relations("users,", 3).is_err());
    assert!(parse_expand_relations("nested:", 3).is_err());
    assert!(parse_expand_relations("bad-rel", 3).is_err());
    assert!(parse_expand_relations("nested:bad-rel", 3).is_err());
    assert!(parse_expand_relations("users,nested:items,nested:payments", 2).is_err());
}

#[test]
fn test_parse_filters_checked_rejects_invalid_filter_column() {
    let err = parse_filters_checked("password-hash.eq=secret").unwrap_err();
    assert!(err.contains("Invalid filter column"));
}

#[test]
fn test_parse_filters_checked_rejects_invalid_percent_encoding() {
    let err = parse_filters_checked("name.eq=%E0%A4%A").unwrap_err();
    assert!(err.contains("Invalid percent-encoded filter value"));
}

#[test]
