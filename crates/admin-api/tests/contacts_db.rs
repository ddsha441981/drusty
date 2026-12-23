//! E2E HTTP tests for companion-app contact label sync (T-072): first sync
//! uploads a raw number per labeled contact (minted into the PII vault, only
//! the `CALLER-n` alias lands in `contact_labels`), later syncs send labels +
//! aliases only, spam marks set the blacklist intent + `spam` mode, lookup
//! resolves the deterministic mode, invalid batches are rejected atomically,
//! and a missing vault yields 503. Skips without `DATABASE_URL`.

use std::sync::Arc;

use admin_api::contacts::MAX_SYNC_CONTACTS;
use admin_api::{router, AppState, Config};
use axum::body::to_bytes;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use pii_guard::Vault as PiiVaultStore;
use router::vault::MasterKey;
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use tower::ServiceExt;
use uuid::Uuid;

const MASTER_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const ADMIN_PASSWORD: &str = "test-admin-pass-672";
const NUMBER_FAMILY: &str = "+919876543210";
const NUMBER_HR: &str = "+919812345678";
const NUMBER_SPAM: &str = "+919800000011";

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<&Value>,
) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let request = match body {
        Some(value) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(value.to_string()))?,
        None => builder.body(axum::body::Body::empty())?,
    };
    let response = match app.clone().oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    };
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await?;
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok((status, value))
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    for table in ["contact_labels", "pii_map"] {
        let sql = format!("DELETE FROM {table} WHERE tenant_id = $1");
        sqlx::query(&sql).bind(tenant).execute(pool).await?;
    }
    sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(pool)
        .await?;
    Ok(())
}

async fn build_state(
    pool: &PgPool,
    tenant: Uuid,
    with_vault: bool,
) -> Result<AppState, Box<dyn std::error::Error>> {
    let master = MasterKey::from_base64(MASTER_B64)?;
    let state = AppState::new(pool.clone(), master, Config::new(ADMIN_PASSWORD, tenant)).await?;
    if !with_vault {
        return Ok(state);
    }
    let pii_master = pii_guard::MasterKey::from_base64(MASTER_B64)?;
    let vault = PiiVaultStore::new(pool.clone(), pii_master);
    Ok(state.with_pii(Arc::new(vault)))
}

#[tokio::test]
async fn contacts_sync_mints_aliases_lookup_and_blacklist_intent(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, 'contacts-api-test')")
        .bind(tenant)
        .execute(&pool)
        .await?;
    let state = Arc::new(build_state(&pool, tenant, true).await?);
    let app = router(state);

    // Auth required.
    let (status, _) = send(&app, Method::GET, "/contacts", None, None).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(
        &app,
        Method::POST,
        "/contacts/sync",
        None,
        Some(&json!({ "contacts": [] })),
    )
    .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Empty list initially.
    let (status, body) = send(&app, Method::GET, "/contacts", Some(ADMIN_PASSWORD), None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["contacts"], json!([]));

    // First sync: one raw number per labeled contact (minimal vault mapping).
    let first = json!({
        "contacts": [
            { "number": NUMBER_FAMILY, "label": "Family" },
            { "number": NUMBER_HR, "label": "HR" },
            { "number": NUMBER_SPAM, "label": "Spam", "blocked": true },
        ]
    });
    let (status, body) = send(
        &app,
        Method::POST,
        "/contacts/sync",
        Some(ADMIN_PASSWORD),
        Some(&first),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "sync failed: {body}");
    assert_eq!(body["synced"], json!(3));
    let contacts = body["contacts"].as_array().cloned().unwrap_or_default();
    assert_eq!(contacts.len(), 3);
    assert_eq!(contacts[0]["alias"], json!("CALLER-1"));
    assert_eq!(contacts[0]["label"], json!("Family"));
    assert_eq!(contacts[0]["pinned_mode"], Value::Null);
    assert_eq!(contacts[0]["blocked"], json!(false));
    assert_eq!(contacts[1]["alias"], json!("CALLER-2"));
    assert_eq!(contacts[2]["alias"], json!("CALLER-3"));
    assert_eq!(contacts[2]["pinned_mode"], json!("spam"));
    assert_eq!(contacts[2]["blocked"], json!(true));
    // Response never echoes raw numbers.
    let body_text = body.to_string();
    for raw in [NUMBER_FAMILY, NUMBER_HR, NUMBER_SPAM] {
        assert!(
            !body_text.contains(raw),
            "raw number leaked in sync response"
        );
    }

    // Deterministic alias lookup returns label + effective mode.
    let (status, body) = send(
        &app,
        Method::GET,
        "/contacts/CALLER-1",
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["contact"]["label"], json!("Family"));
    assert_eq!(body["contact"]["mode"], json!("family"));
    assert_eq!(body["contact"]["blocked"], json!(false));
    let (status, body) = send(
        &app,
        Method::GET,
        "/contacts/CALLER-2",
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["contact"]["mode"], json!("interview"));
    let (status, body) = send(
        &app,
        Method::GET,
        "/contacts/CALLER-3",
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["contact"]["mode"], json!("spam"));
    assert_eq!(body["contact"]["blocked"], json!(true));
    assert_eq!(body["contact"]["pinned_mode"], json!("spam"));
    let (status, _) = send(
        &app,
        Method::GET,
        "/contacts/CALLER-99",
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(
        &app,
        Method::GET,
        "/contacts/not-an-alias",
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Audit diff: contact_labels holds aliases only; pii_map holds ciphertext.
    let label_rows = sqlx::query(
        "SELECT alias, label, pinned_mode, blocked FROM contact_labels \
         WHERE tenant_id = $1 ORDER BY alias",
    )
    .bind(tenant)
    .fetch_all(&pool)
    .await?;
    assert_eq!(label_rows.len(), 3);
    for row in &label_rows {
        let alias: String = row.try_get("alias")?;
        let label: String = row.try_get("label")?;
        let pinned: Option<String> = row.try_get("pinned_mode")?;
        let flat = format!("{alias}|{label}|{}", pinned.unwrap_or_default());
        assert!(alias.starts_with("CALLER-"));
        for raw in [NUMBER_FAMILY, NUMBER_HR, NUMBER_SPAM] {
            let digits = raw.trim_start_matches('+');
            assert!(
                !flat.contains(digits),
                "raw digits stored in contact_labels"
            );
        }
    }
    let pii_rows =
        sqlx::query("SELECT alias, enc_real FROM pii_map WHERE tenant_id = $1 AND kind = 'number'")
            .bind(tenant)
            .fetch_all(&pool)
            .await?;
    assert_eq!(pii_rows.len(), 3, "three vault mappings minted");
    for row in &pii_rows {
        let alias: String = row.try_get("alias")?;
        let enc: Vec<u8> = row.try_get("enc_real")?;
        assert!(alias.starts_with("CALLER-"));
        assert!(!enc.is_empty());
        for raw in [NUMBER_FAMILY, NUMBER_HR, NUMBER_SPAM] {
            assert!(
                !contains_subslice(&enc, raw.as_bytes())
                    && !contains_subslice(&enc, raw.trim_start_matches('+').as_bytes()),
                "vault ciphertext contains plaintext number"
            );
        }
    }

    // Later sync: labels + aliases only (no `number` anywhere); pii_map untouched.
    let resync = json!({
        "contacts": [
            { "alias": "CALLER-2", "label": "Friend", "pinned_mode": "friend" },
            { "alias": "CALLER-1", "label": "Spam", "blocked": true },
        ]
    });
    let resync_text = resync.to_string();
    assert!(!resync_text.contains("\"number\""));
    let (status, body) = send(
        &app,
        Method::POST,
        "/contacts/sync",
        Some(ADMIN_PASSWORD),
        Some(&resync),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "resync failed: {body}");
    assert_eq!(body["synced"], json!(2));
    assert_eq!(body["contacts"][1]["pinned_mode"], json!("spam"));
    let (_, body) = send(
        &app,
        Method::GET,
        "/contacts/CALLER-2",
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(body["contact"]["label"], json!("Friend"));
    assert_eq!(body["contact"]["mode"], json!("friend"));
    let (_, body) = send(
        &app,
        Method::GET,
        "/contacts/CALLER-1",
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(body["contact"]["blocked"], json!(true));
    assert_eq!(body["contact"]["mode"], json!("spam"));
    let pii_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pii_map WHERE tenant_id = $1 AND kind = 'number'")
            .bind(tenant)
            .fetch_one(&pool)
            .await?;
    assert_eq!(pii_count, 3, "alias-only sync must not mint new vault rows");

    // List returns all rows, alias order.
    let (status, body) = send(&app, Method::GET, "/contacts", Some(ADMIN_PASSWORD), None).await?;
    assert_eq!(status, StatusCode::OK);
    let listed = body["contacts"].as_array().cloned().unwrap_or_default();
    assert_eq!(listed.len(), 3);
    assert_eq!(listed[0]["alias"], json!("CALLER-1"));
    assert_eq!(listed[2]["alias"], json!("CALLER-3"));

    // Invalid batches rejected; earlier valid entries in the batch not applied.
    for bad in [
        json!({ "contacts": [{ "alias": "CALLER-2", "number": NUMBER_HR, "label": "Family" }] }),
        json!({ "contacts": [{ "label": "Family" }] }),
        json!({ "contacts": [{ "alias": "CALLER-2", "label": "9876543210" }] }),
        json!({ "contacts": [{ "alias": "CALLER-9", "label": "Family", "pinned_mode": "Bad Mode" }] }),
        json!({ "contacts": [{ "alias": "not-an-alias", "label": "Family" }] }),
    ] {
        let (status, _) = send(
            &app,
            Method::POST,
            "/contacts/sync",
            Some(ADMIN_PASSWORD),
            Some(&bad),
        )
        .await?;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "bad batch must be rejected: {bad}"
        );
    }
    let atomic = json!({
        "contacts": [
            { "alias": "CALLER-2", "label": "Family" },
            { "number": "123", "label": "Friend" },
        ]
    });
    let (status, _) = send(
        &app,
        Method::POST,
        "/contacts/sync",
        Some(ADMIN_PASSWORD),
        Some(&atomic),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "invalid number rejected");
    let (_, body) = send(
        &app,
        Method::GET,
        "/contacts/CALLER-2",
        Some(ADMIN_PASSWORD),
        None,
    )
    .await?;
    assert_eq!(
        body["contact"]["label"],
        json!("Friend"),
        "batch must not partially apply"
    );
    let too_many: Vec<Value> = (0..=MAX_SYNC_CONTACTS)
        .map(|_| json!({ "alias": "CALLER-2", "label": "Family" }))
        .collect();
    let (status, _) = send(
        &app,
        Method::POST,
        "/contacts/sync",
        Some(ADMIN_PASSWORD),
        Some(&json!({ "contacts": too_many })),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // No vault configured -> number entries yield 503, aliases still work.
    let no_vault_state = Arc::new(build_state(&pool, tenant, false).await?);
    let no_vault_app = router(no_vault_state);
    let fresh_number = json!({
        "contacts": [{ "number": "+919855555555", "label": "Family" }]
    });
    let (status, _) = send(
        &no_vault_app,
        Method::POST,
        "/contacts/sync",
        Some(ADMIN_PASSWORD),
        Some(&fresh_number),
    )
    .await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _) = send(
        &no_vault_app,
        Method::POST,
        "/contacts/sync",
        Some(ADMIN_PASSWORD),
        Some(&json!({ "contacts": [{ "alias": "CALLER-3", "label": "Spam", "blocked": true }] })),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);

    cleanup(&pool, tenant).await?;
    Ok(())
}
