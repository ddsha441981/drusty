//! Gateway binary stub (T-006): JSON tracing + `/health` endpoint.

use std::net::SocketAddr;

use gateway::health;
use gateway::telemetry;

#[tokio::main]
async fn main() {
    telemetry::init_json();

    // Sample span tree: call → stage(vad) — shows the per-call span shape in JSON logs.
    let call = telemetry::call_span("CA0000000000000000");
    let _enter_call = call.enter();
    let vad = telemetry::child_span("vad");
    let _enter_vad = vad.enter();
    tracing::info!(caller = "9876543210", "gateway stub started");

    let addr_text = std::env::var("GATEWAY_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".to_owned());
    let addr: SocketAddr = match addr_text.parse() {
        Ok(a) => a,
        Err(err) => {
            tracing::error!(%err, "invalid GATEWAY_ADDR");
            std::process::exit(1);
        }
    };
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(err) => {
            tracing::error!(%err, %addr, "bind failed");
            std::process::exit(1);
        }
    };
    tracing::info!(%addr, "listening");
    if let Err(err) = axum::serve(listener, health::router()).await {
        tracing::error!(%err, "server error");
        std::process::exit(1);
    }
}
