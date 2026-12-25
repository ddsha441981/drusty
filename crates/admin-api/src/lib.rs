//! Admin API: REST + WebSocket endpoints for the browser panel, auth and
//! static assets (T-022).
//!
//! T-022 provides the `/providers` REST surface with single-user bearer auth,
//! masked key responses, provider test-ping and route hot-reload on mutation.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, post, put};
use axum::Router;
use policy::{ControlRegistry, ModeRegistry, ModeSnapshot};
use ports::notify::Notify;
use ports::pii_vault::PiiVault;
use ports::voice_room::VoiceRoom;
use ports::Task;
use router::breaker::Breaker;
use router::budget::{Config as BudgetConfig, Store as BudgetStore};
use router::drain::{Config as DrainConfig, Tracker as DrainTracker};
use router::enforce::Tracker;
use router::pool::{RouteEntry, RouteStore};
use router::vault::{KeyStore, MasterKey};
use sqlx::PgPool;
use tokio::sync::watch;
use tower_http::services::{ServeDir, ServeFile};
use uuid::Uuid;

pub mod actions;
pub mod auth;
pub mod budgets;
pub mod calls;
pub mod contacts;
pub mod digests;
pub mod drain_job;
pub mod export;
pub mod feedback;
pub mod health;
pub mod live_feed;
pub mod modes;
pub mod panel_auth;
pub mod providers;
pub mod retention_job;
pub mod routes;
pub mod summary_job;
pub mod voice_token;

/// Personal tenant id seeded by the baseline migration (v1 single-user).
pub const PERSONAL_TENANT: Uuid = Uuid::from_u128(1);

/// Default request timeout for provider ping calls.
pub const DEFAULT_PING_TIMEOUT: Duration = Duration::from_secs(3);

/// Default voice-room join token lifetime (T-088, ADR-023): 90 s, inside the
/// adapter's 60–120 s window.
pub const DEFAULT_VOICE_TOKEN_TTL_SECS: u64 = 90;

/// Maximum accepted JSON request body size (16 KiB).
const MAX_BODY_BYTES: usize = 16 * 1024;

/// Typed admin-api errors.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Environment configuration is missing or invalid.
    #[error("admin api config error: {0}")]
    Config(&'static str),
    /// Route pool snapshot load failed.
    #[error("route pool error")]
    Pool(#[from] router::pool::Error),
    /// Vault operation failed.
    #[error("key vault error")]
    Vault(#[from] router::vault::Error),
    /// Budget config load failed.
    #[error("budget config error")]
    Budget(#[from] router::budget::Error),
    /// Mode config registry load failed.
    #[error("mode registry error")]
    Modes(#[from] policy::ModeError),
    /// Database operation failed.
    #[error("database error")]
    Db(#[from] sqlx::Error),
    /// HTTP client construction or request failed.
    #[error("http client error")]
    Http(#[from] reqwest::Error),
    /// Key drain config is invalid (unknown timezone or reset hour).
    #[error("key drain config error")]
    Drain(#[from] router::drain::Error),
}

/// Admin API runtime configuration.
#[derive(Clone)]
pub struct Config {
    admin_password: String,
    tenant_id: Uuid,
    ping_timeout: Duration,
    panel_dir: PathBuf,
    drain: DrainConfig,
    voice_token_ttl: Duration,
    gateway_health_url: Option<String>,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("admin_password", &"<redacted>")
            .field("tenant_id", &self.tenant_id)
            .field("ping_timeout", &self.ping_timeout)
            .field("panel_dir", &self.panel_dir)
            .field("drain", &self.drain)
            .field("voice_token_ttl", &self.voice_token_ttl)
            .field("gateway_health_url", &self.gateway_health_url)
            .finish()
    }
}

impl Config {
    /// Builds a config with the default ping timeout (3 s).
    pub fn new(admin_password: impl Into<String>, tenant_id: Uuid) -> Self {
        Self {
            admin_password: admin_password.into(),
            tenant_id,
            ping_timeout: DEFAULT_PING_TIMEOUT,
            panel_dir: PathBuf::from("panel/dist"),
            drain: DrainConfig::default(),
            voice_token_ttl: Duration::from_secs(DEFAULT_VOICE_TOKEN_TTL_SECS),
            gateway_health_url: None,
        }
    }

    /// Overrides the provider ping timeout.
    pub fn with_ping_timeout(mut self, timeout: Duration) -> Self {
        self.ping_timeout = timeout;
        self
    }

    /// Overrides the built panel directory served statically (SPA fallback to
    /// `index.html`).
    pub fn with_panel_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.panel_dir = dir.into();
        self
    }

    /// Directory containing the built panel (`index.html` + assets).
    pub fn panel_dir(&self) -> &std::path::Path {
        &self.panel_dir
    }

    /// Overrides the per-key predictive drain rules (T-078).
    pub fn with_drain_config(mut self, drain: DrainConfig) -> Self {
        self.drain = drain;
        self
    }

    /// Overrides the voice-room join token lifetime (T-088). Values outside
    /// the adapter's 60–120 s window are rejected at mint time.
    pub fn with_voice_token_ttl(mut self, ttl: Duration) -> Self {
        self.voice_token_ttl = ttl;
        self
    }

    /// Voice-room join token lifetime (T-088).
    pub fn voice_token_ttl(&self) -> Duration {
        self.voice_token_ttl
    }

    /// Overrides the gateway `/health` URL polled for watchdog state (T-052).
    pub fn with_gateway_health_url(mut self, url: impl Into<String>) -> Self {
        let url = url.into();
        let trimmed = url.trim();
        self.gateway_health_url = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        };
        self
    }

    /// Gateway `/health` URL for watchdog state, when configured (T-052).
    pub fn gateway_health_url(&self) -> Option<&str> {
        self.gateway_health_url.as_deref()
    }

    /// Loads `ADMIN_PASSWORD` from the environment for the personal tenant.
    pub fn from_env() -> Result<Self, Error> {
        let password = std::env::var("ADMIN_PASSWORD")
            .map_err(|_| Error::Config("ADMIN_PASSWORD is not set"))?;
        if password.is_empty() {
            return Err(Error::Config("ADMIN_PASSWORD is empty"));
        }
        let mut config = Self::new(password, PERSONAL_TENANT);
        if let Ok(dir) = std::env::var("PANEL_DIR") {
            let trimmed = dir.trim();
            if !trimmed.is_empty() {
                config = config.with_panel_dir(trimmed);
            }
        }
        if let Ok(raw) = std::env::var("KEY_DRAIN_CONFIG") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let parsed: DrainConfig = serde_json::from_str(trimmed)
                    .map_err(|_| Error::Config("KEY_DRAIN_CONFIG is not valid JSON"))?;
                config = config.with_drain_config(parsed);
            }
        }
        if let Ok(raw) = std::env::var("LIVEKIT_TOKEN_TTL_SECS") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                config = config.with_voice_token_ttl(voice_token::parse_token_ttl(trimmed)?);
            }
        }
        if let Ok(raw) = std::env::var("GATEWAY_HEALTH_URL") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                config = config.with_gateway_health_url(trimmed);
            }
        }
        Ok(config)
    }

    /// Single-user password expected in `Authorization: Bearer`.
    pub fn admin_password(&self) -> &str {
        &self.admin_password
    }

    /// Tenant all admin operations are scoped to.
    pub fn tenant_id(&self) -> Uuid {
        self.tenant_id
    }

    /// Timeout applied to provider ping requests.
    pub fn ping_timeout(&self) -> Duration {
        self.ping_timeout
    }
}

/// Shared admin API state: DB pool, vault key store, hot-reloadable route
/// snapshots per task and the ping HTTP client.
pub struct AppState {
    pool: PgPool,
    keys: KeyStore,
    config: Config,
    routes: HashMap<Task, RouteStore>,
    modes: ModeRegistry,
    budgets: BudgetStore,
    tracker: Tracker,
    drain: Arc<DrainTracker>,
    http: reqwest::Client,
    pii: Option<Arc<dyn PiiVault>>,
    notify: Option<Arc<dyn Notify>>,
    controls: ControlRegistry,
    idempotency: Mutex<HashMap<(Uuid, String), (u16, serde_json::Value)>>,
    sessions: panel_auth::PanelAuth,
    live: live_feed::LiveHub,
    breaker: Breaker,
    voice_room: Option<VoiceRoomHandle>,
}

struct VoiceRoomHandle {
    provider: Arc<dyn VoiceRoom>,
    url: String,
}

impl AppState {
    /// Builds state and loads initial route snapshots for all four tasks.
    pub async fn new(pool: PgPool, master: MasterKey, config: Config) -> Result<Self, Error> {
        let keys = KeyStore::new(pool.clone(), master);
        let mut routes = HashMap::new();
        for task in [Task::Brain, Task::Classify, Task::Summary, Task::Embed] {
            let store = RouteStore::load(pool.clone(), config.tenant_id(), task).await?;
            routes.insert(task, store);
        }
        let modes =
            ModeRegistry::from_db(&pool, ports::pii_vault::TenantId::new(config.tenant_id()))
                .await?;
        let budgets =
            BudgetStore::from_db(&pool, ports::pii_vault::TenantId::new(config.tenant_id()))
                .await?;
        let tracker = Tracker::new(pool.clone());
        let drain = Arc::new(DrainTracker::new(config.drain.clone())?);
        let http = reqwest::Client::builder()
            .timeout(config.ping_timeout())
            .build()?;
        Ok(Self {
            pool,
            keys,
            config,
            routes,
            modes,
            budgets,
            tracker,
            drain,
            http,
            pii: None,
            notify: None,
            controls: ControlRegistry::new(),
            idempotency: Mutex::new(HashMap::new()),
            sessions: panel_auth::PanelAuth::new(),
            live: live_feed::LiveHub::new(),
            breaker: Breaker::new(router::breaker::Config::default()),
            voice_room: None,
        })
    }

    /// Attaches the PII vault used for authenticated owner export un-masking.
    pub fn with_pii(mut self, vault: Arc<dyn PiiVault>) -> Self {
        self.pii = Some(vault);
        self
    }

    /// Attaches the owner push adapter used by per-call + daily digests (T-057).
    pub fn with_notify(mut self, notify: Arc<dyn Notify>) -> Self {
        self.notify = Some(notify);
        self
    }

    /// Attaches the voice-room adapter and signaling URL used by the
    /// `POST /calls/{call_id}/voice-token` endpoint (T-088, ADR-023).
    pub fn with_voice_room(mut self, provider: Arc<dyn VoiceRoom>, url: impl Into<String>) -> Self {
        self.voice_room = Some(VoiceRoomHandle {
            provider,
            url: url.into(),
        });
        self
    }

    pub(crate) fn voice_room(&self) -> Option<&Arc<dyn VoiceRoom>> {
        self.voice_room.as_ref().map(|handle| &handle.provider)
    }

    pub(crate) fn voice_room_url(&self) -> Option<&str> {
        self.voice_room.as_ref().map(|handle| handle.url.as_str())
    }

    pub(crate) fn voice_token_ttl(&self) -> Duration {
        self.config.voice_token_ttl()
    }

    /// Owner push adapter, when configured (digest pushes disabled otherwise).
    pub(crate) fn notify(&self) -> Option<&Arc<dyn Notify>> {
        self.notify.as_ref()
    }

    pub(crate) fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Shared HTTP client (provider pings; gateway health poll, T-052).
    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Gateway `/health` URL for watchdog state, when configured (T-052).
    pub(crate) fn gateway_health_url(&self) -> Option<&str> {
        self.config.gateway_health_url()
    }

    /// Encrypted provider key store used by the summary job (T-055).
    pub(crate) fn keys(&self) -> &KeyStore {
        &self.keys
    }

    /// Current hot-reloaded route candidates for `task` (T-055 summary job).
    pub(crate) fn current_routes(&self, task: Task) -> Option<Arc<Vec<RouteEntry>>> {
        self.routes.get(&task).map(RouteStore::current)
    }

    /// Hot-reloadable mode registry shared with the call path (T-063).
    pub fn mode_registry(&self) -> &ModeRegistry {
        &self.modes
    }

    /// Current enabled mode snapshot — the next call reads this (T-063).
    pub fn current_modes(&self) -> Arc<ModeSnapshot> {
        self.modes.current()
    }

    /// Subscribes to mode snapshot reloads (T-063 write-through).
    pub fn subscribe_modes(&self) -> watch::Receiver<Arc<ModeSnapshot>> {
        self.modes.subscribe()
    }

    /// Hot-reloadable budget config store (T-065; T-077 reads this).
    pub fn budget_store(&self) -> &BudgetStore {
        &self.budgets
    }

    /// Current budget config snapshot (T-065).
    pub fn current_budget(&self) -> Arc<BudgetConfig> {
        self.budgets.current()
    }

    /// Subscribes to budget config reloads (T-065 write-through).
    pub fn subscribe_budget(&self) -> watch::Receiver<Arc<BudgetConfig>> {
        self.budgets.subscribe()
    }

    /// Budget enforcement tracker shared with the completion path (T-077).
    pub fn budget_tracker(&self) -> &Tracker {
        &self.tracker
    }

    /// Predictive key drain tracker shared with the completion path (T-078).
    pub fn drain_tracker(&self) -> &DrainTracker {
        &self.drain
    }

    /// Shared handle for spawning the quota reset scheduler (T-078).
    pub fn drain_handle(&self) -> Arc<DrainTracker> {
        Arc::clone(&self.drain)
    }

    /// Registry of live call control channels used by the action endpoints.
    pub fn controls(&self) -> &ControlRegistry {
        &self.controls
    }

    /// Panel session cookie store + login failure limiter (T-060).
    pub(crate) fn sessions(&self) -> &panel_auth::PanelAuth {
        &self.sessions
    }

    /// Live call broadcast hub for panel WebSocket subscribers (T-061).
    pub fn live(&self) -> &live_feed::LiveHub {
        &self.live
    }

    /// Per-provider circuit breaker shared with the completion path (T-066).
    pub fn breaker(&self) -> &Breaker {
        &self.breaker
    }

    /// Directory served statically for the panel SPA.
    pub fn panel_dir(&self) -> &std::path::Path {
        self.config.panel_dir()
    }

    pub(crate) fn cached_action(
        &self,
        call_id: Uuid,
        key: &str,
    ) -> Option<(u16, serde_json::Value)> {
        match self.idempotency.lock() {
            Ok(map) => map.get(&(call_id, key.to_owned())).cloned(),
            Err(_) => None,
        }
    }

    pub(crate) fn cache_action(
        &self,
        call_id: Uuid,
        key: String,
        status: u16,
        body: serde_json::Value,
    ) {
        if let Ok(mut map) = self.idempotency.lock() {
            map.insert((call_id, key), (status, body));
        }
    }

    pub(crate) fn pii_vault(&self) -> Option<&dyn PiiVault> {
        self.pii.as_deref()
    }

    /// Tenant id used by every query and mutation.
    pub fn tenant_id(&self) -> Uuid {
        self.config.tenant_id()
    }

    /// Subscribes to route snapshot changes for `task`.
    pub fn subscribe_routes(&self, task: Task) -> Option<watch::Receiver<Arc<Vec<RouteEntry>>>> {
        self.routes.get(&task).map(RouteStore::subscribe)
    }

    /// Reloads every task's route snapshot, notifying watch subscribers.
    pub(crate) async fn reload_routes(&self) -> Result<(), Error> {
        for store in self.routes.values() {
            store.reload().await?;
        }
        Ok(())
    }
}

/// Builds the admin API router with auth middleware and body limit.
pub fn router(state: Arc<AppState>) -> Router {
    let protected = Router::new()
        .route("/providers", get(providers::list).post(providers::add))
        .route("/providers/{id}", put(providers::update))
        .route("/providers/{id}/rotate", post(providers::rotate))
        .route("/providers/{id}/disable", post(providers::disable))
        .route("/providers/{id}/ping", post(providers::ping))
        .route("/keys/health", get(providers::key_health))
        .route("/routes", get(routes::list))
        .route("/routes/{task}/order", put(routes::reorder))
        .route("/modes", get(modes::list))
        .route("/modes/{name}", put(modes::update))
        .route("/budgets", get(budgets::get).put(budgets::update))
        .route("/calls", get(calls::list))
        .route("/calls/search", get(calls::search))
        .route("/calls/{call_id}", get(calls::detail))
        .route("/calls/{call_id}/accept", post(actions::accept))
        .route("/calls/{call_id}/take-message", post(actions::take_message))
        .route("/calls/{call_id}/decline", post(actions::decline))
        .route("/calls/{call_id}/voice-token", post(voice_token::mint))
        .route("/contacts", get(contacts::list))
        .route(
            "/contacts/sync",
            post(contacts::sync).layer(DefaultBodyLimit::max(contacts::SYNC_MAX_BYTES)),
        )
        .route("/contacts/{alias}", get(contacts::lookup))
        .route("/calls/{call_id}/feedback", post(feedback::submit))
        .route("/feedback/stats", get(feedback::stats))
        .route("/health", get(health::get))
        .route("/live/ws", get(live_feed::ws))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_auth,
        ));
    let index = state.panel_dir().join("index.html");
    let panel_dir = state.panel_dir().to_path_buf();
    Router::new()
        .route("/auth/login", post(panel_auth::login))
        .route("/auth/logout", post(panel_auth::logout))
        .route("/auth/session", get(panel_auth::status))
        .route("/calls/{call_id}/export", get(export::export_call))
        .merge(protected)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .fallback_service(ServeDir::new(panel_dir).fallback(ServeFile::new(index)))
        .with_state(state)
}
