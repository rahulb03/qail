//! RLS Integration Tests
//!
//! Tests multi-tenant data isolation using the qail-pg driver.
//! Requires a local PostgreSQL database with RLS policies applied.
//!
//! Run with:
//! ```sh
//! DATABASE_URL="postgresql://qail_app@localhost:5432/qail_test" \
//!     cargo test -p qail-pg --test rls_integration -- --nocapture
//! ```

use qail_core::ast::Qail;
use qail_core::rls::RlsContext;
use qail_pg::PgDriver;

/// Test tenant: Tenant A
const TENANT_A_ID: &str = "00000000-0000-0000-0000-000000000001";
/// Test tenant: Tenant B
const TENANT_B_ID: &str = "00000000-0000-0000-0000-000000000002";

async fn connect() -> PgDriver {
    PgDriver::connect_env()
        .await
        .expect("DATABASE_URL must point to qail_test with qail_app user")
}

#[tokio::test]
#[ignore = "Requires local PostgreSQL with RLS policies"]
async fn test_no_context_sees_nothing() {
    let mut driver = connect().await;

    // Without RLS context, a non-superuser should see zero rows
    // because empty tenant_id matches nothing
    let vessels = driver
        .fetch_all(&Qail::get("vessels").columns(["id"]))
        .await
        .unwrap();

    assert_eq!(
        vessels.len(),
        0,
        "Without RLS context, should see 0 vessels"
    );
}

#[tokio::test]
#[ignore = "Requires local PostgreSQL with RLS policies"]
async fn test_tenant_isolation() {
    let mut driver = connect().await;

    // Set Tenant A context
    driver
        .set_rls_context(RlsContext::tenant(TENANT_A_ID))
        .await
        .unwrap();

    let tenant_a_vessels = driver
        .fetch_all(&Qail::get("vessels").columns(["id", "name"]))
        .await
        .unwrap();

    assert!(
        !tenant_a_vessels.is_empty(),
        "Tenant A should have vessels visible"
    );

    // Switch to Tenant B context
    driver
        .set_rls_context(RlsContext::tenant(TENANT_B_ID))
        .await
        .unwrap();

    let tenant_b_vessels = driver
        .fetch_all(&Qail::get("vessels").columns(["id", "name"]))
        .await
        .unwrap();

    assert!(
        !tenant_b_vessels.is_empty(),
        "Tenant B should have vessels visible"
    );

    // Different tenants see different data
    assert_ne!(
        tenant_a_vessels.len(),
        tenant_b_vessels.len(),
        "Different tenants should see different vessel counts"
    );
}

#[tokio::test]
#[ignore = "Requires local PostgreSQL with RLS policies"]
async fn test_clear_context_revokes_access() {
    let mut driver = connect().await;

    // Set context → see data
    driver
        .set_rls_context(RlsContext::tenant(TENANT_A_ID))
        .await
        .unwrap();

    let with_context = driver
        .fetch_all(&Qail::get("vessels").columns(["id"]))
        .await
        .unwrap();

    assert!(!with_context.is_empty(), "Should see vessels with context");

    // Clear context → see nothing
    driver.clear_rls_context().await.unwrap();

    let without_context = driver
        .fetch_all(&Qail::get("vessels").columns(["id"]))
        .await
        .unwrap();

    assert_eq!(
        without_context.len(),
        0,
        "Should see 0 vessels after clearing context"
    );
}

#[tokio::test]
#[ignore = "Requires local PostgreSQL with RLS policies"]
async fn test_super_admin_bypass() {
    let mut driver = connect().await;

    // Super admin should see ALL vessels across all tenants
    driver
        .set_rls_context(RlsContext::super_admin(
            qail_core::rls::SuperAdminToken::for_system_process("test_super_admin"),
        ))
        .await
        .unwrap();

