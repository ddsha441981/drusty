//! E2E test for the panel Live WebSocket + action flow (T-061): login cookie
//! auth on the WS handshake, snapshot on connect, mock call transcript and
//! usage streaming (cost update well within 2 s), T-048 Accept over HTTP with
//! state update pushed on the socket, call end + reconnect snapshot. Skips
//! without `DATABASE_URL`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use admin_api::live_feed::{LiveMessage, NewLiveCall, TranscriptRole, UsageEvent};
use admin_api::{router, AppState, Config};
use axum::http::header;
use axum::Router;
use domain_core::{CallSession, CallState, Mode, Trigger};
use futures_util::StreamExt;
use policy::{ControlChannel, ControlledSession};
use router::vault::MasterKey;
use serde_json::{json, Value};
use sqlx::PgPool;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;
use uuid::Uuid;

const MASTER_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const ADMIN_PASSWORD: &str = "test-admin-pass-987";

type Socket = WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

fn conversing_session() -> ControlledSession {
    let (session, _) = CallSession::start();
    let mut controlled = ControlledSession::new(session);
    let _ = controlled.apply_trigger(Trigger::GreetingComplete);
    let _ = controlled.apply_trigger(Trigger::ModeClassified(Mode::Normal));
    controlled
}

fn spawn_mock_session(mut channel: ControlChannel) -> tokio::task::JoinHandle<CallState> {
    tokio::spawn(async move {
        let mut session = conversing_session();
        let mut ticker = tokio::time::interval(Duration::from_millis(50));
        loop {
            tokio::select! {
                keep = channel.serve(&mut session) => {
                    if !keep {
                        break;
                    }
                }
                _ = ticker.tick() => {}
            }
        }
        session.state()
    })
}

async fn next_frame(socket: &mut Socket) -> Result<Value, Box<dyn std::error::Error>> {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(2), socket.next())
            .await?
            .ok_or("socket closed")??;
        match frame {
            Message::Text(text) => return Ok(serde_json::from_str(text.as_str())?),
            Message::Ping(_) | Message::Pong(_) => {}
            other => return Err(format!("unexpected frame: {other:?}").into()),
        }
    }
}

async fn connect_socket(
    addr: std::net::SocketAddr,
    cookie: &str,
) -> Result<Socket, Box<dyn std::error::Error>> {
    let mut request = format!("ws://{addr}/live/ws").into_client_request()?;
    request
        .headers_mut()
        .insert("cookie", HeaderValue::from_str(cookie)?);
    let (socket, _response) = connect_async(request).await?;
    Ok(socket)
}

async fn login_cookie(
    client: &reqwest::Client,
    addr: std::net::SocketAddr,
) -> Result<String, Box<dyn std::error::Error>> {
    let response = client
        .post(format!("http://{addr}/auth/login"))
        .json(&json!({ "password": ADMIN_PASSWORD }))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let set_cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .ok_or("missing set-cookie")?
        .to_str()?;
    Ok(set_cookie
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned())
}

#[tokio::test]
async fn live_ws_streams_mock_call_transcript_cost_and_actions(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant)
        .bind("live-ws-test")
        .execute(&pool)
        .await?;
    let call_sid = format!("CA-T061-{}", Uuid::new_v4());
    let call_id: Uuid = sqlx::query_scalar(
        "INSERT INTO calls (tenant_id, call_sid, alias, consent_note) \
         VALUES ($1, $2, 'CALLER-4', 'recorded by AI assistant') RETURNING id",
    )
    .bind(tenant)
    .bind(&call_sid)
    .fetch_one(&pool)
    .await?;

    let panel_dir = std::env::temp_dir().join(format!("drusty-panel-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&panel_dir)?;
    std::fs::write(
        panel_dir.join("index.html"),
        "<!doctype html><title>panel</title>",
    )?;
    let master = MasterKey::from_base64(MASTER_B64)?;
    let config = Config::new(ADMIN_PASSWORD, tenant).with_panel_dir(&panel_dir);
    let state = Arc::new(AppState::new(pool.clone(), master, config).await?);
    let (channel, _sender) = state.controls().register(call_sid.clone());
    let session = spawn_mock_session(channel);

    let app: Router = router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::new();

    // Unauthenticated WS upgrade is rejected before the socket opens.
    let response = client.get(format!("http://{addr}/live/ws")).send().await?;
    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);

    let cookie = login_cookie(&client, addr).await?;
    let mut socket = connect_socket(addr, &cookie).await?;

    // Snapshot first: no active calls yet.
    let snapshot = next_frame(&mut socket).await?;
    assert_eq!(snapshot["type"], "snapshot");
    assert_eq!(snapshot["calls"], json!([]));

    state.live().call_started(NewLiveCall {
        call_id,
        call_sid: call_sid.clone(),
        alias: "CALLER-4".to_owned(),
        label: Some("Family".to_owned()),
        masked: "98xxxx3210".to_owned(),
        mode: Some("normal".to_owned()),
        state: "greeting".to_owned(),
        started_at: None,
    })?;
    let started = next_frame(&mut socket).await?;
    assert_eq!(started["type"], "call_started");
    assert_eq!(started["call"]["call_id"], call_id.to_string());
    assert_eq!(started["call"]["alias"], "CALLER-4");
    assert_eq!(started["call"]["label"], "Family");
    assert_eq!(started["call"]["masked"], "98xxxx3210");
    assert_eq!(started["call"]["state"], "greeting");
    assert_eq!(started["call"]["total_cost_usd"], json!(0.0));

    state
        .live()
        .transcript(call_id, TranscriptRole::Caller, "Hello, I need help")?;
    let line = next_frame(&mut socket).await?;
    assert_eq!(line["type"], "transcript");
    assert_eq!(line["call_id"], call_id.to_string());
    assert_eq!(line["role"], "caller");
    assert_eq!(line["text"], "Hello, I need help");

    state
        .live()
        .transcript(call_id, TranscriptRole::Assistant, "Sure, how can I help?")?;
    let line = next_frame(&mut socket).await?;
    assert_eq!(line["type"], "transcript");
    assert_eq!(line["role"], "assistant");
    assert_eq!(line["text"], "Sure, how can I help?");

    state.live().usage(
        call_id,
        UsageEvent {
            task: "brain".to_owned(),
            model: "qwen/qwen3.7-flash".to_owned(),
            input_tokens: 120,
            output_tokens: 40,
            cost_usd: 0.0005,
        },
    )?;
    let usage = next_frame(&mut socket).await?;
    assert_eq!(usage["type"], "usage");
    assert_eq!(usage["cost_usd"], json!(0.0005));
    assert_eq!(usage["total_cost_usd"], json!(0.0005));

    // Second usage event must reach the client (and update the total) < 2 s.
    let started_at = Instant::now();
    state.live().usage(
        call_id,
        UsageEvent {
            task: "summary".to_owned(),
            model: "qwen/qwen3.7-flash".to_owned(),
            input_tokens: 50,
            output_tokens: 20,
            cost_usd: 0.0007,
        },
    )?;
    let usage = next_frame(&mut socket).await?;
    let elapsed = started_at.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "cost update took {elapsed:?}"
    );
    assert_eq!(usage["type"], "usage");
    let total = usage["total_cost_usd"].as_f64().ok_or("missing total")?;
    assert!((total - 0.0012).abs() < 1e-9, "total was {total}");

    // Action button path: T-048 Accept over HTTP with the same session cookie.
    let response = client
        .post(format!("http://{addr}/calls/{call_id}/accept"))
        .header(header::COOKIE, &cookie)
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: Value = response.json().await?;
    assert_eq!(body["action"], "accept");
    assert_eq!(body["status"], "applied");
    assert_eq!(body["state"], "transferring");
    let state_frame = next_frame(&mut socket).await?;
    assert_eq!(state_frame["type"], "state_changed");
    assert_eq!(state_frame["call_id"], call_id.to_string());
    assert_eq!(state_frame["state"], "transferring");

    // Call end is broadcast and removed from the active set.
    state.live().call_ended(call_id)?;
    let ended = next_frame(&mut socket).await?;
    assert_eq!(ended["type"], "call_ended");
    assert_eq!(ended["call_id"], call_id.to_string());
    if let Err(err) = socket.close(None).await {
        return Err(format!("close failed: {err}").into());
    }

    // Reconnect snapshot reflects persisted transcript + cost while active is
    // gone; verify with a second mock call that snapshot replays state.
    let other = Uuid::new_v4();
    state.live().call_started(NewLiveCall {
        call_id: other,
        call_sid: format!("CA-T061-B-{}", Uuid::new_v4()),
        alias: "CALLER-9".to_owned(),
        label: None,
        masked: "97xxxx3435".to_owned(),
        mode: Some("interview".to_owned()),
        state: "conversing".to_owned(),
        started_at: None,
    })?;
    state
        .live()
        .transcript(other, TranscriptRole::Caller, "Replay me")?;
    state.live().usage(
        other,
        UsageEvent {
            task: "brain".to_owned(),
            model: "qwen/qwen3.7-flash".to_owned(),
            input_tokens: 1,
            output_tokens: 1,
            cost_usd: 0.01,
        },
    )?;
    let mut second = connect_socket(addr, &cookie).await?;
    let snapshot = next_frame(&mut second).await?;
    assert_eq!(snapshot["type"], "snapshot");
    let calls = snapshot["calls"].as_array().ok_or("calls not array")?;
    assert_eq!(calls.len(), 1);
    let first = calls.first().ok_or("missing call")?;
    assert_eq!(first["call_id"], other.to_string());
    assert_eq!(first["transcript"][0]["text"], "Replay me");
    assert_eq!(first["total_cost_usd"], json!(0.01));
    let _ = second.close(None).await;

    // Live frames deserialize back into the frozen contract type.
    let roundtrip: LiveMessage = serde_json::from_value(started)?;
    assert!(matches!(roundtrip, LiveMessage::CallStarted { .. }));

    server.abort();
    session.abort();
    let _ = std::fs::remove_dir_all(&panel_dir);
    let _ = sqlx::query("DELETE FROM calls WHERE tenant_id = $1")
        .bind(tenant)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(&pool)
        .await;
    Ok(())
}
