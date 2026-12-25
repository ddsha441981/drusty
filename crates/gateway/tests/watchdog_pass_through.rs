//! Synthetic-latency integration test for the T-052 watchdog pass-through:
//! rolling p95 > 3 s for 2 min engages message-taking degradation, /health
//! surfaces the state + WatchdogEvent, and a healthy window recovers. Prints
//! the watchdog timeline to stderr for the T-052 drill (`--nocapture`).

use std::io::Write as _;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use gateway::health;
use gateway::watchdog::{Config, EventKind, State, Watchdog, BUDGET_MS, PASS_THROUGH_INSTRUCTION};
use policy::{DetailSharing, ModePolicy, TransferMode};
use tower::ServiceExt;

async fn get_health(watchdog: &Watchdog) -> Result<(StatusCode, String), String> {
    let request = Request::builder()
        .uri("/health")
        .body(Body::empty())
        .map_err(|e| e.to_string())?;
    let response = health::router(watchdog.clone())
        .oneshot(request)
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024)
        .await
        .map_err(|e| e.to_string())?;
    Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
}

fn sample_policy() -> ModePolicy {
    ModePolicy {
        detail_sharing: DetailSharing::Full,
        transfer: TransferMode::OwnerApproval,
        take_message: false,
        schedule_callback: true,
        caller_memory_depth: 2,
    }
}

#[tokio::test]
async fn synthetic_latency_engages_pass_through_and_recovers(
) -> Result<(), Box<dyn std::error::Error>> {
    let watchdog = Watchdog::with_config(Config {
        budget_ms: BUDGET_MS,
        window: 10,
        sustain: Duration::from_secs(120),
    });
    let base = Instant::now();
    let policy = sample_policy();
    let prompt = "You are Drusty, the AI call secretary.";
    let mut log = std::io::stderr().lock();

    // Healthy baseline window: p95 = 1200 ms, watchdog stays Normal.
    for second in 0..10 {
        let _ = watchdog.record_at(1_200, base + Duration::from_secs(second));
    }
    assert_eq!(watchdog.state(), State::Normal);
    writeln!(
        log,
        "watchdog timeline: t=0..9s healthy p95_ms=1200 state=normal"
    )?;

    // Sustained slow period: one sample every 10 s from t=10 s to t=130 s.
    // The first slow sample starts the over-budget clock; t=130 s reaches the
    // 120 s sustain window and enters pass-through.
    for step in 1..=13 {
        let at = base + Duration::from_secs(step * 10);
        assert_eq!(watchdog.record_at(3_500, at), 3_500);
        if step < 13 {
            assert_eq!(watchdog.state(), State::Normal);
        } else {
            assert_eq!(watchdog.state(), State::PassThrough);
        }
    }
    assert!(watchdog.is_pass_through());

    // Pass-through degradation: message-taking policy + minimal-turn prompt.
    let degraded = watchdog.effective_policy(&policy);
    assert_eq!(degraded.transfer, TransferMode::Never);
    assert!(degraded.take_message);
    assert!(!degraded.schedule_callback);
    assert_eq!(degraded.detail_sharing, policy.detail_sharing);
    assert_eq!(degraded.caller_memory_depth, policy.caller_memory_depth);
    let degraded_prompt = watchdog.apply_prompt(prompt);
    assert!(degraded_prompt.starts_with(prompt));
    assert!(degraded_prompt.ends_with(PASS_THROUGH_INSTRUCTION));

    // Health API shows pass-through state + the entered event.
    let (status, body) = get_health(&watchdog).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("\"state\":\"pass_through\""), "body: {body}");
    assert!(
        body.contains("\"kind\":\"pass_through_entered\""),
        "body: {body}"
    );
    assert!(body.contains("\"p95_ms\":3500"), "body: {body}");
    writeln!(
        log,
        "watchdog timeline: t=130s p95_ms=3500 state=pass_through event=pass_through_entered policy=message_only prompt=minimal_turns health=pass_through"
    )?;

    // Healthy window from t=140 s to t=230 s flushes the slow samples out.
    for step in 14..=23 {
        let at = base + Duration::from_secs(step * 10);
        let _ = watchdog.record_at(1_200, at);
    }
    assert_eq!(watchdog.state(), State::Normal);
    assert_eq!(watchdog.effective_policy(&policy), policy);
    assert_eq!(watchdog.apply_prompt(prompt), prompt);

    let (status, body) = get_health(&watchdog).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("\"state\":\"normal\""), "body: {body}");
    assert!(
        body.contains("\"kind\":\"pass_through_recovered\""),
        "body: {body}"
    );

    let snapshot = watchdog.status();
    assert_eq!(snapshot.events.len(), 2);
    assert_eq!(
        snapshot.events.first().map(|event| event.kind),
        Some(EventKind::PassThroughEntered)
    );
    assert_eq!(
        snapshot.events.get(1).map(|event| event.kind),
        Some(EventKind::PassThroughRecovered)
    );
    for event in &snapshot.events {
        writeln!(
            log,
            "watchdog timeline: {} p95_ms={} budget_ms={} at_ms={}",
            event.kind.as_str(),
            event.p95_ms,
            event.budget_ms,
            event.at_ms
        )?;
    }
    writeln!(
        log,
        "watchdog timeline: t=140..230s healthy p95_ms=1200 state=normal event=pass_through_recovered policy=restored prompt=restored health=normal"
    )?;
    Ok(())
}
