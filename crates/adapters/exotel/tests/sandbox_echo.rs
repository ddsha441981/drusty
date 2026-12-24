//! Ignored live helper: minimal Exotel AgentStream echo server for the T-082
//! sandbox call. Brings up a WebSocket listener (default `127.0.0.1:18089`),
//! logs each AgentStream event summary to a file (no caller numbers, no audio
//! bytes), and echoes `media` payloads back on the same socket.
//!
//! Run while the tunnel is up and the call is placed:
//! `SANDBOX_WS_ADDR=127.0.0.1:18089 SANDBOX_EVENT_LOG=/tmp/exotel-events.log \
//!  SANDBOX_MAX_SECS=120 cargo test -p exotel --features client --test sandbox_echo -- --ignored --nocapture`

use std::io::Write;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::time::Instant;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

fn append_log(path: &str, line: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

fn event_summary(event: &str, msg: &Value) -> String {
    let seq = msg
        .get("sequence_number")
        .and_then(Value::as_str)
        .unwrap_or("-");
    let stream = msg.get("stream_sid").and_then(Value::as_str).unwrap_or("-");
    match event {
        "start" => {
            let start = msg.get("start");
            let call_sid = start
                .and_then(|s| s.get("call_sid"))
                .and_then(Value::as_str)
                .unwrap_or("-");
            let account_sid = start
                .and_then(|s| s.get("account_sid"))
                .and_then(Value::as_str)
                .unwrap_or("-");
            let format = start
                .and_then(|s| s.get("media_format"))
                .cloned()
                .unwrap_or(Value::Null);
            let custom_keys: Vec<String> = start
                .and_then(|s| s.get("custom_parameters"))
                .and_then(Value::as_object)
                .map(|map| map.keys().cloned().collect())
                .unwrap_or_default();
            let has_from = start
                .and_then(|s| s.get("from"))
                .and_then(Value::as_str)
                .is_some();
            let has_to = start
                .and_then(|s| s.get("to"))
                .and_then(Value::as_str)
                .is_some();
            format!(
                "event=start seq={seq} stream_sid={stream} call_sid={call_sid} account_sid={account_sid} media_format={format} custom_keys={custom_keys:?} from_present={has_from} to_present={has_to}"
            )
        }
        "media" => {
            let media = msg.get("media");
            let chunk = media
                .and_then(|m| m.get("chunk"))
                .and_then(Value::as_str)
                .unwrap_or("-");
            let timestamp = media
                .and_then(|m| m.get("timestamp"))
                .and_then(Value::as_str)
                .unwrap_or("-");
            let payload_len = media
                .and_then(|m| m.get("payload"))
                .and_then(Value::as_str)
                .map(str::len)
                .unwrap_or(0);
            format!(
                "event=media seq={seq} stream_sid={stream} chunk={chunk} timestamp={timestamp} payload_b64_len={payload_len}"
            )
        }
        "stop" => {
            let reason = msg
                .get("stop")
                .and_then(|s| s.get("reason"))
                .and_then(Value::as_str)
                .unwrap_or("-");
            format!("event=stop seq={seq} stream_sid={stream} reason={reason}")
        }
        other => format!("event={other} seq={seq} stream_sid={stream}"),
    }
}

#[tokio::test]
#[ignore = "live Exotel sandbox echo server; run while placing the sandbox call"]
async fn sandbox_agentstream_echo_server() {
    let addr = std::env::var("SANDBOX_WS_ADDR").unwrap_or_else(|_| "127.0.0.1:18089".to_owned());
    let log_path = std::env::var("SANDBOX_EVENT_LOG")
        .unwrap_or_else(|_| "/tmp/exotel-agentstream-events.log".to_owned());
    let max_secs: u64 = std::env::var("SANDBOX_MAX_SECS")
        .ok()
        .and_then(|raw| raw.parse().ok())
        .unwrap_or(120);
    let listener = TcpListener::bind(&addr).await;
    assert!(listener.is_ok(), "bind failed on {addr}");
    let Ok(listener) = listener else { return };
    let deadline = Instant::now() + Duration::from_secs(max_secs);
    append_log(&log_path, &format!("listening addr={addr}"));

    let mut accepted = 0_u32;
    loop {
        let now = Instant::now();
        if now >= deadline {
            append_log(&log_path, "deadline reached");
            return;
        }
        let wait = deadline - now;
        let accepted_conn = tokio::time::timeout(wait, listener.accept()).await;
        let Ok(Ok((stream, _peer))) = accepted_conn else {
            append_log(&log_path, "deadline reached");
            return;
        };
        accepted = accepted.saturating_add(1);
        append_log(&log_path, &format!("accepted connection #{accepted}"));
        let Ok(mut ws) = accept_async(stream).await else {
            append_log(&log_path, "ws handshake failed");
            continue;
        };
        let mut stream_sid = String::new();
        let mut media_echoed = 0_u64;
        loop {
            let next = tokio::time::timeout(Duration::from_secs(30), ws.next()).await;
            let Ok(Some(Ok(message))) = next else {
                append_log(&log_path, "socket closed or idle");
                break;
            };
            let Message::Text(text) = message else {
                continue;
            };
            let Ok(msg) = serde_json::from_str::<Value>(&text) else {
                append_log(&log_path, "non-json frame ignored");
                continue;
            };
            let event = msg.get("event").and_then(Value::as_str).unwrap_or("-");
            append_log(&log_path, &event_summary(event, &msg));
            match event {
                "connected" => {
                    let _ = ws
                        .send(Message::Text(
                            json!({"event": "connected", "media_echoed": media_echoed})
                                .to_string()
                                .into(),
                        ))
                        .await;
                }
                "start" => {
                    if let Some(sid) = msg
                        .get("start")
                        .and_then(|s| s.get("stream_sid"))
                        .and_then(Value::as_str)
                    {
                        stream_sid = sid.to_owned();
                    }
                    let _ = stream_sid.len();
                }
                "media" => {
                    if let Some(payload) = msg
                        .get("media")
                        .and_then(|m| m.get("payload"))
                        .and_then(Value::as_str)
                    {
                        media_echoed = media_echoed.saturating_add(1);
                        let echo = json!({
                            "event": "media",
                            "stream_sid": stream_sid,
                            "media": {"payload": payload}
                        });
                        if ws
                            .send(Message::Text(echo.to_string().into()))
                            .await
                            .is_err()
                        {
                            append_log(&log_path, "echo send failed");
                            break;
                        }
                        if media_echoed.is_multiple_of(25) {
                            append_log(&log_path, &format!("echoed_media={media_echoed}"));
                        }
                    }
                }
                "stop" => {
                    append_log(
                        &log_path,
                        &format!("stop received echoed_media={media_echoed}"),
                    );
                    let _ = ws.close(None).await;
                    break;
                }
                _ => {}
            }
        }
        let _ = ws.close(None).await;
        if Instant::now() >= deadline {
            append_log(&log_path, "deadline reached");
            return;
        }
    }
}
