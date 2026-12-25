//! Layered, typed configuration with `tokio::watch` hot-reload (T-005).
//!
//! Resolution chain (references/architecture-spec.md §6):
//! `tenant override → owner prefs → mode defaults → code defaults`.
//! v1 wires only the last two; the same [`Overlay`] type serves every layer.
//!
//! Secrets never come from config files: they enter only via environment
//! variables ([`Secrets`]), and [`Overlay`] denies unknown keys so a secret
//! name placed in a TOML layer fails to load.
//!
//! ## How admin-api will write overrides later
//!
//! 1. Admin API validates the override payload into an [`Overlay`].
//! 2. It persists the override layer (tenant-scoped row / file) — never the
//!    resolved config, and never any secret.
//! 3. It rebuilds the layer list and calls [`Store::reload`], which resolves
//!    and broadcasts a new snapshot to every subscriber via `tokio::watch`.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use tokio::sync::watch;

/// Code-default values for gateway configuration.
pub const DEFAULT_MAX_CALL_DURATION_SECS: u64 = 300;
/// Seconds of caller silence before the silence prompt fires.
pub const DEFAULT_SILENCE_PROMPT_SECS: u64 = 5;
/// Default greeting, including the consent line (ADR-009).
pub const DEFAULT_GREETING: &str =
    "Namaste, ye call ek AI assistant dwara record ki ja rahi hai. Main kaise madad kar sakta hoon?";
/// Default filler phrase used to mask provider swaps (L-05).
pub const DEFAULT_FILLER: &str = "ek second…";
/// Maximum characters buffered without sentence punctuation before the
/// splitter forces a split at a natural boundary (T-030 length heuristic).
pub const DEFAULT_SENTENCE_MAX_CHARS: usize = 180;
/// Default Silero VAD speech probability threshold in thousandths (T-029).
pub const DEFAULT_VAD_THRESHOLD_MILLI: u16 = 500;
/// Default contiguous speech required to confirm speech start (T-029).
pub const DEFAULT_VAD_MIN_SPEECH_MS: u64 = 64;
/// Default trailing caller silence before end-of-speech (T-029 aggressive
/// endpointing: seven 32 ms Silero frames = 224 ms, inside the 250 ms budget).
pub const DEFAULT_VAD_ENDPOINT_SILENCE_MS: u64 = 224;

/// Errors produced while loading configuration layers.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The layer file could not be read.
    #[error("config io error: {0}")]
    Io(#[from] std::io::Error),
    /// The layer file is not valid TOML or contains unknown keys.
    #[error("config parse error: {0}")]
    Parse(#[from] toml::de::Error),
}

/// Fully resolved gateway configuration (code defaults + applied layers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Hard cap on call duration in seconds (MEMORY §4: 5-minute cap).
    pub max_call_duration_secs: u64,
    /// Silence duration before the agent prompts the caller.
    pub silence_prompt_secs: u64,
    /// Greeting text; must carry the consent line (ADR-009).
    pub greeting: String,
    /// Filler phrase spoken while a provider swap is in flight.
    pub filler: String,
    /// Sentence splitter length-heuristic limit in characters (T-030).
    pub sentence_max_chars: usize,
    /// Silero VAD speech probability threshold in thousandths (T-029).
    pub vad_threshold_milli: u16,
    /// Contiguous speech required to confirm speech start in ms (T-029).
    pub vad_min_speech_ms: u64,
    /// Trailing silence before end-of-speech endpoint in ms (T-029).
    pub vad_endpoint_silence_ms: u64,
    /// Optional path to a Silero VAD ONNX model overriding the embedded asset.
    pub vad_model_path: Option<String>,
}

impl Config {
    /// Code-default configuration (lowest priority layer).
    pub fn code_defaults() -> Self {
        Self {
            max_call_duration_secs: DEFAULT_MAX_CALL_DURATION_SECS,
            silence_prompt_secs: DEFAULT_SILENCE_PROMPT_SECS,
            greeting: DEFAULT_GREETING.to_owned(),
            filler: DEFAULT_FILLER.to_owned(),
            sentence_max_chars: DEFAULT_SENTENCE_MAX_CHARS,
            vad_threshold_milli: DEFAULT_VAD_THRESHOLD_MILLI,
            vad_min_speech_ms: DEFAULT_VAD_MIN_SPEECH_MS,
            vad_endpoint_silence_ms: DEFAULT_VAD_ENDPOINT_SILENCE_MS,
            vad_model_path: None,
        }
    }

    /// Applies a higher-priority overlay on top of this configuration.
    pub fn apply(&mut self, overlay: &Overlay) {
        if let Some(v) = overlay.max_call_duration_secs {
            self.max_call_duration_secs = v;
        }
        if let Some(v) = overlay.silence_prompt_secs {
            self.silence_prompt_secs = v;
        }
        if let Some(v) = &overlay.greeting {
            self.greeting = v.clone();
        }
        if let Some(v) = &overlay.filler {
            self.filler = v.clone();
        }
        if let Some(v) = overlay.sentence_max_chars {
            self.sentence_max_chars = v;
        }
        if let Some(v) = overlay.vad_threshold_milli {
            self.vad_threshold_milli = v;
        }
        if let Some(v) = overlay.vad_min_speech_ms {
            self.vad_min_speech_ms = v;
        }
        if let Some(v) = overlay.vad_endpoint_silence_ms {
            self.vad_endpoint_silence_ms = v;
        }
        if let Some(v) = &overlay.vad_model_path {
            self.vad_model_path = Some(v.clone());
        }
    }
}

/// A partial configuration layer. Unknown keys are rejected so secrets or
/// typos cannot silently enter config files.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overlay {
    /// Overrides [`Config::max_call_duration_secs`].
    pub max_call_duration_secs: Option<u64>,
    /// Overrides [`Config::silence_prompt_secs`].
    pub silence_prompt_secs: Option<u64>,
    /// Overrides [`Config::greeting`].
    pub greeting: Option<String>,
    /// Overrides [`Config::filler`].
    pub filler: Option<String>,
    /// Overrides [`Config::sentence_max_chars`].
    pub sentence_max_chars: Option<usize>,
    /// Overrides [`Config::vad_threshold_milli`].
    pub vad_threshold_milli: Option<u16>,
    /// Overrides [`Config::vad_min_speech_ms`].
    pub vad_min_speech_ms: Option<u64>,
    /// Overrides [`Config::vad_endpoint_silence_ms`].
    pub vad_endpoint_silence_ms: Option<u64>,
    /// Overrides [`Config::vad_model_path`].
    pub vad_model_path: Option<String>,
}

impl Overlay {
    /// Parses a TOML overlay; unknown keys (including secret names) error.
    pub fn from_toml(text: &str) -> Result<Self, Error> {
        Ok(toml::from_str(text)?)
    }
}

/// Resolves layers in ascending priority order:
/// `code defaults → mode defaults → owner prefs → tenant override`.
pub fn resolve(layers: &[Overlay]) -> Config {
    let mut config = Config::code_defaults();
    for layer in layers {
        config.apply(layer);
    }
    config
}

/// Loads a TOML overlay layer from disk.
pub fn load_layer_file(path: &Path) -> Result<Overlay, Error> {
    let text = std::fs::read_to_string(path)?;
    Overlay::from_toml(&text)
}

/// Hot-reloadable configuration store backed by `tokio::watch`.
#[derive(Debug, Clone)]
pub struct Store {
    tx: watch::Sender<Arc<Config>>,
}

impl Store {
    /// Creates a store from already-resolved configuration.
    pub fn new(initial: Config) -> Self {
        let (tx, _rx) = watch::channel(Arc::new(initial));
        Self { tx }
    }

    /// Current resolved configuration snapshot.
    pub fn current(&self) -> Arc<Config> {
        self.tx.borrow().clone()
    }

    /// Subscribes to configuration changes.
    pub fn subscribe(&self) -> watch::Receiver<Arc<Config>> {
        self.tx.subscribe()
    }

    /// Re-resolves `layers` and broadcasts the new snapshot to subscribers.
    pub fn reload(&self, layers: &[Overlay]) -> Arc<Config> {
        let next = Arc::new(resolve(layers));
        let _ = self.tx.send_replace(next.clone());
        next
    }
}

/// Waits for the next configuration change and returns the new snapshot.
pub async fn next_change(rx: &mut watch::Receiver<Arc<Config>>) -> Option<Arc<Config>> {
    rx.changed().await.ok()?;
    Some(rx.borrow_and_update().clone())
}

/// Environment-only secrets. Not deserializable, never printed.
#[derive(Clone)]
pub struct Secrets {
    master_key: String,
    database_url: String,
    admin_password: String,
}

impl Secrets {
    /// Reads secrets from the process environment.
    pub fn from_env() -> Result<Self, Error> {
        fn var(name: &str) -> Result<String, Error> {
            std::env::var(name).map_err(|e| {
                Error::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("missing secret env var {name}: {e}"),
                ))
            })
        }
        Ok(Self {
            master_key: var("MASTER_KEY")?,
            database_url: var("DATABASE_URL")?,
            admin_password: var("ADMIN_PASSWORD")?,
        })
    }

    /// Exposes the master key to the vault module only.
    pub fn master_key(&self) -> &str {
        &self.master_key
    }

    /// Exposes the database DSN.
    pub fn database_url(&self) -> &str {
        &self.database_url
    }

    /// Exposes the admin password.
    pub fn admin_password(&self) -> &str {
        &self.admin_password
    }
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Secrets")
            .field("master_key", &"<redacted>")
            .field("database_url", &"<redacted>")
            .field("admin_password", &"<redacted>")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(max_call: Option<u64>, silence: Option<u64>, greeting: Option<&str>) -> Overlay {
        Overlay {
            max_call_duration_secs: max_call,
            silence_prompt_secs: silence,
            greeting: greeting.map(str::to_owned),
            filler: None,
            sentence_max_chars: None,
            ..Overlay::default()
        }
    }

    #[test]
    fn code_defaults_match_hard_constraints() {
        let c = Config::code_defaults();
        assert_eq!(c.max_call_duration_secs, 300);
        assert_eq!(c.silence_prompt_secs, 5);
        assert_eq!(c.sentence_max_chars, DEFAULT_SENTENCE_MAX_CHARS);
        assert_eq!(c.vad_threshold_milli, 500);
        assert_eq!(c.vad_min_speech_ms, 64);
        assert_eq!(c.vad_endpoint_silence_ms, 224);
        assert_eq!(c.vad_model_path, None);
        assert!(c.greeting.contains("AI assistant"));
    }

    #[test]
    fn resolve_with_no_layers_returns_defaults() {
        assert_eq!(resolve(&[]), Config::code_defaults());
    }

    #[test]
    fn later_layers_win_over_earlier_layers() {
        let mode_defaults = layer(Some(120), None, Some("mode greeting"));
        let owner_prefs = layer(Some(240), Some(8), None);
        let tenant_override = layer(None, Some(3), Some("tenant greeting"));

        let resolved = resolve(&[mode_defaults, owner_prefs, tenant_override]);

        assert_eq!(resolved.max_call_duration_secs, 240);
        assert_eq!(resolved.silence_prompt_secs, 3);
        assert_eq!(resolved.greeting, "tenant greeting");
        assert_eq!(resolved.filler, DEFAULT_FILLER);
    }

    #[test]
    fn empty_overlay_changes_nothing() {
        assert_eq!(resolve(&[Overlay::default()]), Config::code_defaults());
    }

    #[test]
    fn vad_overlay_applies() {
        let resolved = resolve(&[Overlay {
            vad_threshold_milli: Some(600),
            vad_min_speech_ms: Some(96),
            vad_endpoint_silence_ms: Some(192),
            vad_model_path: Some("/models/silero_vad.onnx".to_owned()),
            ..Overlay::default()
        }]);
        assert_eq!(resolved.vad_threshold_milli, 600);
        assert_eq!(resolved.vad_min_speech_ms, 96);
        assert_eq!(resolved.vad_endpoint_silence_ms, 192);
        assert_eq!(
            resolved.vad_model_path.as_deref(),
            Some("/models/silero_vad.onnx")
        );
    }

    #[test]
    fn sentence_max_chars_overlay_applies() {
        let resolved = resolve(&[Overlay {
            sentence_max_chars: Some(120),
            ..Overlay::default()
        }]);
        assert_eq!(resolved.sentence_max_chars, 120);
    }

    #[test]
    fn unknown_or_secret_key_in_overlay_is_rejected() {
        let err = Overlay::from_toml("max_call_duration_secs = 60\nmaster_key = \"leak\"\n");
        assert!(matches!(err, Err(Error::Parse(_))));
    }

    #[test]
    fn valid_toml_overlay_parses() {
        let parsed = Overlay::from_toml("silence_prompt_secs = 7\n");
        assert!(parsed.is_ok());
        if let Ok(o) = parsed {
            assert_eq!(o.silence_prompt_secs, Some(7));
            assert_eq!(o.max_call_duration_secs, None);
            assert_eq!(o.sentence_max_chars, None);
        }
    }

    #[test]
    fn load_layer_file_reads_toml_from_disk() {
        let path = std::env::temp_dir().join(format!("drusty-config-{}.toml", std::process::id()));
        assert!(std::fs::write(&path, "greeting = \"from file\"\n").is_ok());
        let loaded = load_layer_file(&path);
        std::fs::remove_file(&path).ok();
        assert!(loaded.is_ok());
        if let Ok(overlay) = loaded {
            assert_eq!(overlay.greeting.as_deref(), Some("from file"));
        }
    }

    #[test]
    fn load_layer_file_missing_path_is_io_error() {
        let path = std::env::temp_dir().join("drusty-does-not-exist.toml");
        assert!(matches!(load_layer_file(&path), Err(Error::Io(_))));
    }

    #[tokio::test]
    async fn reload_broadcasts_to_subscribers() {
        let store = Store::new(Config::code_defaults());
        let mut rx = store.subscribe();
        assert_eq!(store.current().max_call_duration_secs, 300);

        let next = store.reload(&[layer(Some(90), None, None)]);

        assert_eq!(next.max_call_duration_secs, 90);
        let received = next_change(&mut rx).await;
        assert!(received.is_some());
        if let Some(config) = received {
            assert_eq!(config.max_call_duration_secs, 90);
        }
        assert_eq!(store.current().max_call_duration_secs, 90);
    }

    #[tokio::test]
    async fn reload_without_subscribers_still_updates_current() {
        let store = Store::new(Config::code_defaults());
        store.reload(&[layer(None, Some(2), None)]);
        assert_eq!(store.current().silence_prompt_secs, 2);
    }

    #[test]
    fn secrets_debug_redacts_values() {
        let s = Secrets {
            master_key: "super-secret".to_owned(),
            database_url: "postgres://user:pw@host/db".to_owned(),
            admin_password: "hunter2".to_owned(),
        };
        let rendered = format!("{s:?}");
        assert!(!rendered.contains("super-secret"));
        assert!(!rendered.contains("hunter2"));
        assert!(!rendered.contains("postgres://"));
        assert!(rendered.contains("<redacted>"));
    }

    #[test]
    fn secrets_from_env_reads_only_environment() {
        let missing = ["MASTER_KEY", "DATABASE_URL", "ADMIN_PASSWORD"]
            .iter()
            .any(|k| std::env::var_os(k).is_none());
        if missing {
            assert!(matches!(Secrets::from_env(), Err(Error::Io(_))));
        }
    }
}
