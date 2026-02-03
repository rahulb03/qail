/// WhatsApp Insights Query - QAIL Builder API Example
/// This demonstrates how to build the complex WhatsApp insights query
/// using QAIL's programmatic builder API with all the new features:
/// - COUNT(DISTINCT col)
/// - COUNT(*) FILTER (WHERE ...)  
/// - CASE WHEN ... THEN ... END
/// - Type casting (::float8)
use qail_core::ast::*;
use qail_core::transpiler::ToSql;

fn main() {
    // Build the stats CTE subquery
    let mut stats_query = Qail::get("whatsapp_messages");

    // COUNT(DISTINCT phone_number) AS total_contacts
    stats_query.columns.push(Expr::Aggregate {
        col: "phone_number".to_string(),
        func: AggregateFunc::Count,
        distinct: true,
        filter: None,
        alias: Some("total_contacts".to_string()),
        args: vec![],
        order_by: vec![],
        within_group: vec![],
    });

    // COUNT(*) AS total_messages
    stats_query.columns.push(Expr::Aggregate {
        col: "*".to_string(),
        func: AggregateFunc::Count,
        distinct: false,
        filter: None,
        alias: Some("total_messages".to_string()),
        args: vec![],
        order_by: vec![],
        within_group: vec![],
    });

    // COUNT(*) FILTER (WHERE direction = 'outbound' AND created_at > NOW() - INTERVAL '24 hours') AS messages_sent_24h
    stats_query.columns.push(Expr::Aggregate {
        col: "*".to_string(),
        func: AggregateFunc::Count,
        distinct: false,
        filter: Some(vec![
            Condition {
                left: Expr::Named("direction".to_string()),
                op: Operator::Eq,
                value: Value::String("outbound".to_string()),
                is_array_unnest: false,
            },
            Condition {
                left: Expr::Named("created_at".to_string()),
                op: Operator::Gt,
                value: Value::Function("NOW() - INTERVAL '24 hours'".to_string()),
                is_array_unnest: false,
            },
        ]),
        alias: Some("messages_sent_24h".to_string()),
        args: vec![],
        order_by: vec![],
        within_group: vec![],
    });

    // COUNT(*) FILTER (WHERE direction = 'inbound' AND created_at > NOW() - INTERVAL '24 hours') AS messages_received_24h
    stats_query.columns.push(Expr::Aggregate {
        col: "*".to_string(),
        func: AggregateFunc::Count,
        distinct: false,
        filter: Some(vec![
            Condition {
                left: Expr::Named("direction".to_string()),
                op: Operator::Eq,
                value: Value::String("inbound".to_string()),
                is_array_unnest: false,
            },
            Condition {
                left: Expr::Named("created_at".to_string()),
                op: Operator::Gt,
                value: Value::Function("NOW() - INTERVAL '24 hours'".to_string()),
                is_array_unnest: false,
            },
        ]),
        alias: Some("messages_received_24h".to_string()),
        args: vec![],
        order_by: vec![],
        within_group: vec![],
    });

    // COUNT(*) FILTER (WHERE direction = 'inbound' AND status = 'received') AS unread_messages
    stats_query.columns.push(Expr::Aggregate {
        col: "*".to_string(),
        func: AggregateFunc::Count,
        distinct: false,
        filter: Some(vec![
            Condition {
                left: Expr::Named("direction".to_string()),
                op: Operator::Eq,
