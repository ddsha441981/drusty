//! Admin API binary (T-022): JSON tracing and the `/providers` REST surface.
//! Env: `DATABASE_URL`, `MASTER_KEY`, `ADMIN_PASSWORD`, optional
//! `ADMIN_API_ADDR` (default `127.0.0.1:8081`).

use std::net::SocketAddr;
use std::sync::Arc;

use admin_api::{router, AppState, Config};
use router::vault::MasterKey;
use sqlx::PgPool;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let config = match Config::from_env() {
        Ok(config) => config,
        Err(err) => {
            tracing::error!(%err, "admin api config invalid");
            std::process::exit(1);
        }
    };
    let database_url = match std::env::var("DATABASE_URL") {
        Ok(url) => url,
        Err(_) => {
            tracing::error!("DATABASE_URL is not set");
            std::process::exit(1);
        }
    };
    let master = match MasterKey::from_env() {
        Ok(master) => master,
        Err(err) => {
            tracing::error!(%err, "MASTER_KEY invalid");
            std::process::exit(1);
        }
    };
    let pool = match PgPool::connect(&database_url).await {
        Ok(pool) => pool,
        Err(err) => {
            tracing::error!(%err, "database connection failed");
            std::process::exit(1);
        }
    };
    let mut state = match AppState::new(pool.clone(), master, config).await {
        Ok(state) => state,
        Err(err) => {
            tracing::error!(%err, "admin api init failed");
            std::process::exit(1);
        }
    };
    match pii_guard::MasterKey::from_env() {
        Ok(pii_master) => {
            state = state.with_pii(Arc::new(pii_guard::Vault::new(pool.clone(), pii_master)));
        }
        Err(_) => {
            tracing::warn!("MASTER_KEY unavailable for pii vault; export stays masked-only");
        }
    }
    let state = Arc::new(state);
    // T-055: shared outbox consumer + post-call summary worker. The consumer
    // drains `events_outbox` onto the in-process bus; the summary job reacts
    // to `call_ended` events off the request path.
    let bus = policy::EventBus::new(policy::EVENT_CHANNEL_CAPACITY);
    tokio::spawn(policy::run_outbox_consumer(
        policy::Outbox::new(pool),
        bus.clone(),
        policy::OUTBOX_POLL_INTERVAL,
    ));
    tokio::spawn(admin_api::summary_job::run(state.clone(), bus.subscribe()));
    let addr_text = std::env::var("ADMIN_API_ADDR").unwrap_or_else(|_| "127.0.0.1:8081".to_owned());
    let addr: SocketAddr = match addr_text.parse() {
        Ok(addr) => addr,
        Err(err) => {
            tracing::error!(%err, "invalid ADMIN_API_ADDR");
            std::process::exit(1);
        }
    };
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(err) => {
            tracing::error!(%err, %addr, "bind failed");
            std::process::exit(1);
        }
    };
    tracing::info!(%addr, "admin api listening");
    if let Err(err) = axum::serve(listener, router(state)).await {
        tracing::error!(%err, "server error");
        std::process::exit(1);
    }
}
