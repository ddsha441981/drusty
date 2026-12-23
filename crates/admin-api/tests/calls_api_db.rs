//! E2E tests for T-064 backend support: filtered + paginated `GET /calls`,
//! `GET /calls/{id}` detail (summary, action items, reason, masked
//! transcript, feedback) and `GET /calls/search` full-text search over the
//! scrubbed transcript corpus. Skips when `DATABASE_URL` is unset.

use std::sync::Arc;

use admin_api::{router, AppState, Config};
use axum::body::to_bytes;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use router::vault::MasterKey;
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const MASTER_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const ADMIN_PASSWORD: &str = "test-admin-pass-987";

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
) -> Result<(StatusCode, Vec<u8>), Box<dyn std::error::Error>> {
    let mut builder = Request::builder().method(method).uri(uri);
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

fn parse(bytes: &[u8]) -> Result<Value, Box<dyn std::error::Error>> {
    Ok(serde_json::from_slice(bytes)?)
}

struct Seed<'a> {
    id: Uuid,
    call_sid: &'a str,
    alias: &'a str,
    mode: &'a str,
    started_at: &'a str,
    summary: Option<&'a str>,
    reason: Option<&'a str>,
    action_items: &'a str,
}

async fn insert_call(pool: &PgPool, tenant: Uuid, call: &Seed<'_>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO calls (id, tenant_id, call_sid, alias, mode, flow, started_at, ended_at, \
         consent_note, summary, reason, urgency_max, action_items) \
         VALUES ($1, $2, $3, $4, $5, 'direct', $6::timestamptz, \
                 $6::timestamptz + INTERVAL '4 minutes', 'Consent disclosed.', \
                 $7, $8, 2, $9::jsonb)",
    )
    .bind(call.id)
    .bind(tenant)
    .bind(call.call_sid)
    .bind(call.alias)
    .bind(call.mode)
    .bind(call.started_at)
    .bind(call.summary)
    .bind(call.reason)
    .bind(call.action_items)
    .execute(pool)
    .await?;
    Ok(())
}

async fn insert_transcript(
    pool: &PgPool,
    tenant: Uuid,
    call_id: Uuid,
    ts: &str,
    role: &str,
    text: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO transcripts (tenant_id, call_id, ts, role, text_masked) \
         VALUES ($1, $2, $3::timestamptz, $4, $5)",
    )
    .bind(tenant)
    .bind(call_id)
    .bind(ts)
    .bind(role)
    .bind(text)
    .execute(pool)
    .await?;
    Ok(())
}

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    for statement in [
        "DELETE FROM call_feedback WHERE tenant_id = $1",
        "DELETE FROM transcripts WHERE tenant_id = $1",
        "DELETE FROM calls WHERE tenant_id = $1",
        "DELETE FROM tenants WHERE id = $1",
    ] {
        sqlx::query(statement).bind(tenant).execute(pool).await?;
    }
    Ok(())
}

#[tokio::test]
async fn calls_list_filters_pagination_detail_and_search() -> Result<(), Box<dyn std::error::Error>>
{
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind("calls-api-test")
        .execute(&pool)
        .await?;
    let c1 = Uuid::new_v4();
    let c2 = Uuid::new_v4();
    let c3 = Uuid::new_v4();
    insert_call(
        &pool,
        tenant,
        &Seed {
            id: c1,
            call_sid: "CA-064-1",
            alias: "CALLER-1",
            mode: "interview",
            started_at: "2026-12-20T09:00:00Z",
            summary: Some("HR called about the DevOps role."),
            reason: Some("Job interview follow-up"),
            action_items: r#"["Call back HR","Share slot"]"#,
        },
    )
    .await?;
    insert_call(
        &pool,
        tenant,
        &Seed {
            id: c2,
            call_sid: "CA-064-2",
            alias: "CALLER-2",
            mode: "family",
            started_at: "2026-12-22T18:30:00Z",
            summary: None,
            reason: Some("Pending payment reminder"),
            action_items: "[]",
        },
    )
    .await?;
    insert_call(
        &pool,
        tenant,
        &Seed {
            id: c3,
            call_sid: "CA-064-3",
            alias: "CALLER-3",
            mode: "interview",
            started_at: "2026-12-23T11:00:00Z",
            summary: Some("Recruiter confirmed the interview slot."),
            reason: None,
            action_items: r#"["Confirm interview slot"]"#,
        },
    )
    .await?;
    insert_transcript(
        &pool,
        tenant,
        c1,
        "2026-12-20T09:00:05Z",
        "caller",
        "I wanted to check the payment status for the invoice.",
    )
    .await?;
    insert_transcript(
        &pool,
        tenant,
        c1,
        "2026-12-20T09:00:09Z",
        "assistant",
        "Sure, I can note that for the owner. Caller number 98xxxx3210 is masked.",
    )
    .await?;
    insert_transcript(
        &pool,
        tenant,
        c3,
        "2026-12-23T11:00:04Z",
        "caller",
        "The interview slot works for me.",
    )
    .await?;
    sqlx::query(
        "INSERT INTO call_feedback (tenant_id, call_id, mode, prompt_version, rating) \
         VALUES ($1, $2, 'interview', '1111111111111111', 'up'), \
                ($1, $3, 'family', '2222222222222222', 'down')",
    )
    .bind(tenant)
    .bind(c1)
    .bind(c2)
    .execute(&pool)
    .await?;
    let master = MasterKey::from_base64(MASTER_B64)?;
    let config = Config::new(ADMIN_PASSWORD, tenant);
    let state = Arc::new(AppState::new(pool.clone(), master, config).await?);
    let app = router(state);
    let bearer = Some(ADMIN_PASSWORD);

    // Auth required on all three endpoints.
    for uri in [
        "/calls".to_owned(),
        "/calls/search?q=payment".to_owned(),
        format!("/calls/{c1}"),
    ] {
        let (status, _) = send(&app, Method::GET, &uri, None).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri} without bearer");
    }

    // List: newest first, flattened call fields + feedback rating.
    let (status, bytes) = send(&app, Method::GET, "/calls", bearer).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let body = parse(&bytes)?;
    assert_eq!(body["total"], 3);
    assert_eq!(body["limit"], 20);
    assert_eq!(body["offset"], 0);
    let calls = body["calls"].as_array().ok_or("calls array")?;
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0]["id"], c3.to_string());
    assert_eq!(calls[0]["mode"], "interview");
    assert_eq!(calls[0]["feedback"], Value::Null);
    assert_eq!(
        calls[0]["summary"],
        "Recruiter confirmed the interview slot."
    );
    assert_eq!(
        calls[0]["action_items"],
        serde_json::json!(["Confirm interview slot"])
    );
    assert_eq!(calls[1]["id"], c2.to_string());
    assert_eq!(calls[1]["feedback"], "down");
    assert_eq!(calls[1]["reason"], "Pending payment reminder");
    assert_eq!(calls[2]["id"], c1.to_string());
    assert_eq!(calls[2]["feedback"], "up");
    assert_eq!(calls[2]["reason"], "Job interview follow-up");
    assert_eq!(calls[2]["alias"], "CALLER-1");

    // Pagination: limit/offset with total independent of the page.
    let (status, bytes) = send(&app, Method::GET, "/calls?limit=1&offset=1", bearer).await?;
    assert_eq!(status, StatusCode::OK);
    let body = parse(&bytes)?;
    assert_eq!(body["total"], 3);
    assert_eq!(body["limit"], 1);
    assert_eq!(body["offset"], 1);
    assert_eq!(body["calls"].as_array().map(Vec::len), Some(1));
    assert_eq!(body["calls"][0]["id"], c2.to_string());

    // Filters: mode, feedback=up/down/none, date range.
    let cases = [
        ("/calls?mode=interview", vec![c3, c1]),
        ("/calls?mode=family", vec![c2]),
        ("/calls?feedback=up", vec![c1]),
        ("/calls?feedback=down", vec![c2]),
        ("/calls?feedback=none", vec![c3]),
        ("/calls?from=2026-12-22&to=2026-12-22", vec![c2]),
        ("/calls?from=2026-12-21", vec![c3, c2]),
        ("/calls?to=2026-12-20", vec![c1]),
        ("/calls?mode=interview&feedback=up", vec![c1]),
    ];
    for (uri, expected) in cases {
        let (status, bytes) = send(&app, Method::GET, uri, bearer).await?;
        assert_eq!(status, StatusCode::OK, "{uri}");
        let body = parse(&bytes)?;
        let ids: Vec<String> = body["calls"]
            .as_array()
            .ok_or("calls array")?
            .iter()
            .filter_map(|call| call["id"].as_str().map(str::to_owned))
            .collect();
        let expected: Vec<String> = expected.iter().map(Uuid::to_string).collect();
        assert_eq!(ids, expected, "{uri}");
        assert_eq!(
            body["total"],
            i64::try_from(expected.len()).unwrap_or_default(),
            "{uri}"
        );
    }

    // Invalid filters are 400s.
    for uri in [
        "/calls?mode=Bad%20Mode",
        "/calls?feedback=sideways",
        "/calls?from=not-a-date",
        "/calls?to=2026-13-40",
    ] {
        let (status, _) = send(&app, Method::GET, uri, bearer).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
    }

    // Detail: call + reason + feedback + chronological masked transcript.
    let (status, bytes) = send(&app, Method::GET, &format!("/calls/{c1}"), bearer).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let body = parse(&bytes)?;
    assert_eq!(body["id"], c1.to_string());
    assert_eq!(body["reason"], "Job interview follow-up");
    assert_eq!(body["summary"], "HR called about the DevOps role.");
    assert_eq!(body["feedback"]["rating"], "up");
    assert_eq!(body["feedback"]["prompt_version"], "1111111111111111");
    let transcript = body["transcript"].as_array().ok_or("transcript array")?;
    assert_eq!(transcript.len(), 2);
    assert_eq!(transcript[0]["role"], "caller");
    assert_eq!(
        transcript[0]["text_masked"],
        "I wanted to check the payment status for the invoice."
    );
    assert!(transcript[1]["text_masked"]
        .as_str()
        .is_some_and(|text| text.contains("98xxxx3210")));
    assert!(!String::from_utf8_lossy(&bytes).contains("9876543210"));

    let (status, bytes) = send(&app, Method::GET, &format!("/calls/{c2}"), bearer).await?;
    assert_eq!(status, StatusCode::OK);
    let body = parse(&bytes)?;
    assert_eq!(body["feedback"]["rating"], "down");
    assert_eq!(body["transcript"].as_array().map(Vec::len), Some(0));

    let (status, _) = send(
        &app,
        Method::GET,
        &format!("/calls/{}", Uuid::new_v4()),
        bearer,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Search: known phrase hits, G8 masked output, empty hits for no match.
    let (status, bytes) = send(&app, Method::GET, "/calls/search?q=payment", bearer).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let body = parse(&bytes)?;
    assert_eq!(body["query"], "payment");
    let hits = body["hits"].as_array().ok_or("hits array")?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["call_id"], c1.to_string());
    assert_eq!(hits[0]["alias"], "CALLER-1");
    assert_eq!(hits[0]["role"], "caller");
    assert_eq!(
        hits[0]["text_masked"],
        "I wanted to check the payment status for the invoice."
    );

    let (status, bytes) = send(&app, Method::GET, "/calls/search?q=interview", bearer).await?;
    assert_eq!(status, StatusCode::OK);
    let body = parse(&bytes)?;
    let hits = body["hits"].as_array().ok_or("hits array")?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["call_id"], c3.to_string());

    let (status, bytes) =
        send(&app, Method::GET, "/calls/search?q=unmatchedphrase", bearer).await?;
    assert_eq!(status, StatusCode::OK);
    let body = parse(&bytes)?;
    assert_eq!(body["hits"].as_array().map(Vec::len), Some(0));

    let (status, _) = send(&app, Method::GET, "/calls/search?q=", bearer).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, bytes) = send(&app, Method::GET, "/calls/search?q=9876543210", bearer).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body = parse(&bytes)?;
    assert!(body["error"]
        .as_str()
        .is_some_and(|message| message.contains("phone number")));

    cleanup(&pool, tenant).await?;
    Ok(())
}
