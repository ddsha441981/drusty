//! E2E tests for `GET /calls/{call_id}/export` (T-037): unauthenticated and
//! wrong-token requests get masked-only output; a valid app bearer session
//! un-masks alias targets through the vault. Skips when `DATABASE_URL` is
//! unset.

use std::sync::Arc;

use admin_api::{router, AppState, Config};
use axum::body::to_bytes;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use memory::{TranscriptRole, TranscriptStore};
use pii_guard::MemoryVault;
use ports::pii_vault::{CallerAlias, PiiVault, TenantId};
use router::vault::MasterKey;
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const MASTER_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const ADMIN_PASSWORD: &str = "test-admin-pass-987";

async fn get(
    app: &Router,
    uri: &str,
    bearer: Option<&str>,
) -> Result<(StatusCode, Vec<u8>), Box<dyn std::error::Error>> {
    let mut builder = Request::builder().method(Method::GET).uri(uri);
    if let Some(token) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = match app
        .clone()
        .oneshot(builder.body(axum::body::Body::empty())?)
        .await
    {
        Ok(response) => response,
        Err(never) => match never {},
    };
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await?;
    Ok((status, bytes.to_vec()))
}

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM calls WHERE tenant_id = $1")
        .bind(tenant)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
async fn export_requires_auth_to_unmask_alias() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant_uuid = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant_uuid)
        .bind("admin-export-test")
        .execute(&pool)
        .await?;
    let tenant = TenantId::new(tenant_uuid);
    let call_id: Uuid = sqlx::query_scalar(
        "INSERT INTO calls (tenant_id, call_sid, alias, consent_note) \
         VALUES ($1, $2, 'CALLER-1', 'recorded by AI assistant') RETURNING id",
    )
    .bind(tenant_uuid)
    .bind(format!("CC{}", Uuid::new_v4()))
    .fetch_one(&pool)
    .await?;

    let vault: Arc<dyn PiiVault> = Arc::new(MemoryVault::new());
    let tokenized = vault.tokenize(tenant, "9876543210", None).await?;
    assert_eq!(tokenized, CallerAlias::new("CALLER-1"));
    let store = TranscriptStore::new(pool.clone(), vault.clone());
    let appended = store
        .append(
            tenant,
            call_id,
            TranscriptRole::Caller,
            "CALLER-1 called about 9876543210",
        )
        .await?;
    assert!(!appended.text_masked.contains("9876543210"));
    assert!(appended.text_masked.contains("98xxxx3210"));

    let master = MasterKey::from_base64(MASTER_B64)?;
    let config = Config::new(ADMIN_PASSWORD, tenant_uuid);
    let state = Arc::new(
        AppState::new(pool.clone(), master, config)
            .await?
            .with_pii(vault),
    );
    let app = router(state);
    let path = format!("/calls/{call_id}/export");

    // No auth: 200 masked only.
    let (status, body) = get(&app, &path, None).await?;
    assert_eq!(status, StatusCode::OK);
    let text = String::from_utf8_lossy(&body);
    assert!(
        !text.contains("9876543210"),
        "unauth export leaked raw: {text}"
    );
    let json: Value = serde_json::from_slice(&body)?;
    assert_eq!(json["masked"], true);
    assert_eq!(json["alias"], "CALLER-1");
    assert_eq!(
        json["transcripts"][0]["text"],
        "CALLER-1 called about 98xxxx3210"
    );

    // Wrong token: still masked only, not an error with data.
    let (status, body) = get(&app, &path, Some("wrong-pass")).await?;
    assert_eq!(status, StatusCode::OK);
    let text = String::from_utf8_lossy(&body);
    assert!(
        !text.contains("9876543210"),
        "wrong-auth export leaked raw: {text}"
    );
    let json: Value = serde_json::from_slice(&body)?;
    assert_eq!(json["masked"], true);

    // Valid app bearer: alias resolved for owner.
    let (status, body) = get(&app, &path, Some(ADMIN_PASSWORD)).await?;
    assert_eq!(status, StatusCode::OK);
    let json: Value = serde_json::from_slice(&body)?;
    assert_eq!(json["masked"], false);
    assert_eq!(
        json["transcripts"][0]["text"],
        "9876543210 called about 98xxxx3210"
    );

    // Unknown call → 404 (no details).
    let missing = format!("/calls/{}/export", Uuid::new_v4());
    let (status, _) = get(&app, &missing, Some(ADMIN_PASSWORD)).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    cleanup(&pool, tenant_uuid).await?;
    Ok(())
}
