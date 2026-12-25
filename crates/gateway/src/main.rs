//! Gateway binary (T-006/T-010/T-011/T-012/T-014/T-015/T-052): JSON tracing,
//! `/health` with watchdog state, signed inbound webhook with owner loop guard,
//! failsafe fallback + voicemail routes and Media Streams WebSocket with the
//! echo session app.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use gateway::config::{Config, Store};
use gateway::echo;
use gateway::exotel_media;
use gateway::fallback;
use gateway::health;
use gateway::identity::{ContactLabels, MemoryLabels, PgLabels};
use gateway::media;
use gateway::room_bridge;
use gateway::telemetry;
use gateway::usage_meter::{self, PgMeter};
use gateway::watchdog::Watchdog;
use gateway::webhook::{self, InboundState, DEFAULT_OWNER_APP_IDENTITY};
use pii_guard::{MasterKey, PiiVault, Vault};
use ports::telephony::AppIdentity;
use ports::voice_room::VoiceRoom;
use sqlx::PgPool;

#[tokio::main]
async fn main() {
    telemetry::init_json();

    let twilio_config = match twilio::Config::from_env() {
        Ok(config) => config,
        Err(err) => {
            tracing::error!(%err, "twilio config invalid; set TWILIO_ACCOUNT_SID and TWILIO_AUTH_TOKEN");
            std::process::exit(1);
        }
    };
    let public_url =
        std::env::var("GATEWAY_PUBLIC_URL").unwrap_or_else(|_| "https://localhost:8080".to_owned());
    let owner_number = std::env::var("OWNER_NUMBER")
        .ok()
        .map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty());
    let owner_app_identity = std::env::var("OWNER_APP_IDENTITY")
        .ok()
        .map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty())
        .unwrap_or_else(|| DEFAULT_OWNER_APP_IDENTITY.to_owned());
    let auth_token = twilio_config.auth_token().to_owned();
    let account_sid = twilio_config.account_sid().to_owned();
    let (pii, labels, pool) = build_identity().await;
    let usage_pool = pool.clone();
    let config = Arc::new(Store::new(Config::code_defaults()));
    let watchdog_settings = config.current().watchdog_config();
    let watchdog_budget_ms = watchdog_settings.budget_ms;
    let watchdog = Watchdog::with_config(watchdog_settings);
    let state = InboundState {
        telephony: Arc::new(twilio::Client::new(twilio_config)),
        auth_token,
        account_sid,
        public_url,
        owner_number,
        owner_app_identity: AppIdentity::new(owner_app_identity),
        pii,
        labels,
        config,
        flow: Arc::new(policy::ToggleStore::new(policy::ToggleState::On)),
        pool,
    };
    tracing::info!(
        guard = state.owner_number.is_some(),
        "owner loop guard configured"
    );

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
    let echo_delay_ms = match std::env::var("GATEWAY_ECHO_DELAY_MS") {
        Ok(raw) => match raw.parse::<u64>() {
            Ok(v) => v,
            Err(err) => {
                tracing::error!(%err, "invalid GATEWAY_ECHO_DELAY_MS");
                std::process::exit(1);
            }
        },
        Err(_) => echo::DEFAULT_DELAY_MS,
    };
    let voice_room = build_voice_room();
    let bridge_ttl = match std::env::var("LIVEKIT_TOKEN_TTL_SECS") {
        Ok(raw) => match room_bridge::Settings::parse_token_ttl(&raw) {
            Ok(ttl) => ttl,
            Err(err) => {
                tracing::error!(%err, "invalid LIVEKIT_TOKEN_TTL_SECS");
                std::process::exit(1);
            }
        },
        Err(_) => Duration::from_secs(room_bridge::DEFAULT_TOKEN_TTL_SECS),
    };
    let usage_settings = match usage_meter::Settings::from_env() {
        Ok(settings) => settings,
        Err(err) => {
            tracing::error!(%err, "invalid LiveKit metering config");
            std::process::exit(1);
        }
    };
    tracing::info!(
        %addr,
        echo_delay_ms,
        watchdog_budget_ms,
        "listening"
    );
    let mut app = health::router(watchdog)
        .merge(webhook::router(state.clone()))
        .merge(fallback::router(state))
        .merge(media::router(echo::factory(Duration::from_millis(
            echo_delay_ms,
        ))));
    if let Some(voice_room) = voice_room {
        let usage = usage_pool.map(|pool| PgMeter::into_sink(pool, usage_settings));
        let settings = room_bridge::Settings {
            token_ttl: bridge_ttl,
            usage,
        };
        app = app.merge(exotel_media::router(room_bridge::factory(
            voice_room, settings,
        )));
    }
    if let Err(err) = axum::serve(listener, app).await {
        tracing::error!(%err, "server error");
        std::process::exit(1);
    }
}

/// Builds the voice-room adapter from `LIVEKIT_*` when configured; `None`
/// disables the Exotel AgentStream → room bridge endpoint (Twilio path stays).
fn build_voice_room() -> Option<Arc<dyn VoiceRoom>> {
    match livekit_adapter::Config::from_env() {
        Ok(config) => Some(Arc::new(livekit_adapter::Client::new(config))),
        Err(err) => {
            tracing::warn!(
                %err,
                event = "voice_room_disabled",
                "LiveKit env not set; Exotel room bridge disabled"
            );
            None
        }
    }
}

/// Wires caller tokenization (T-034) when `DATABASE_URL` + `MASTER_KEY` are
/// available and consent-note persistence (T-038) whenever the database is
/// reachable; otherwise runs in fail-safe unknown-caller mode.
async fn build_identity() -> (
    Option<Arc<dyn PiiVault>>,
    Arc<dyn ContactLabels>,
    Option<PgPool>,
) {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        tracing::warn!("DATABASE_URL unset; caller tokenization and consent persistence disabled");
        return (None, Arc::new(MemoryLabels::new()), None);
    };
    let pool = match PgPool::connect(&database_url).await {
        Ok(pool) => pool,
        Err(err) => {
            tracing::warn!(%err, "database connect failed; caller tokenization and consent persistence disabled");
            return (None, Arc::new(MemoryLabels::new()), None);
        }
    };
    let labels: Arc<dyn ContactLabels> = Arc::new(PgLabels::new(pool.clone()));
    let Ok(master_b64) = std::env::var("MASTER_KEY") else {
        tracing::warn!("MASTER_KEY unset; caller tokenization disabled");
        return (None, labels, Some(pool));
    };
    let master = match MasterKey::from_base64(&master_b64) {
        Ok(master) => master,
        Err(err) => {
            tracing::warn!(%err, "MASTER_KEY invalid; caller tokenization disabled");
            return (None, labels, Some(pool));
        }
    };
    let vault: Arc<dyn PiiVault> = Arc::new(Vault::new(pool.clone(), master));
    (Some(vault), labels, Some(pool))
}
