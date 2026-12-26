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

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use tokio::sync::watch;

/// Code-default values for gateway configuration.
pub const DEFAULT_MAX_CALL_DURATION_SECS: u64 = 300;
/// Tighter default per-call cap in seconds for spam-flagged callers (T-076).
pub const DEFAULT_SPAM_MAX_CALL_DURATION_SECS: u64 = 60;
/// Graceful Hinglish wrap copy spoken when the duration cap fires (T-076).
pub const DEFAULT_WRAP_MESSAGE: &str = policy::DEFAULT_WRAP_MESSAGE;
/// Seconds of caller silence before the silence prompt fires.
pub const DEFAULT_SILENCE_PROMPT_SECS: u64 = 5;
/// Gentle Hinglish prompt after caller silence (T-031). No fabricated claims
/// (ADR-008); AI-recording disclosure stays in the greeting (ADR-009).
pub const DEFAULT_SILENCE_PROMPT: &str =
    "Hello, aap sun pa rahe hain? Aap aaram se boliye, main yahin hoon.";
/// Default greeting, including the consent line (ADR-009).
pub const DEFAULT_GREETING: &str =
    "Namaste, ye call ek AI assistant dwara record ki ja rahi hai. Main kaise madad kar sakta hoon?";
/// Default Hinglish filler phrase bank used to mask provider swaps/gaps
/// (T-023, T-031), rotated in this order.
pub const DEFAULT_FILLERS: [&str; 4] = [
    "ek second…",
    "ji, ek second…",
    "haan ji, ek pal…",
    "bas ek pal…",
];
/// Legacy single-filler default (first phrase of [`DEFAULT_FILLERS`]).
pub const DEFAULT_FILLER: &str = DEFAULT_FILLERS[0];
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

/// Resolved voice copy for one mode (T-031): silence prompt timing/text and
/// the filler phrase bank. Always has a non-empty prompt and filler bank.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyDeck {
    /// Seconds of caller silence before the prompt fires; `0` disables it.
    pub silence_prompt_secs: u64,
    /// Gentle prompt spoken once per silence episode.
    pub silence_prompt: String,
    /// Non-empty filler phrases rotated across swaps/gaps.
    pub fillers: Vec<String>,
    /// Effective per-call duration cap in seconds for this mode (T-076);
    /// spam callers get the tighter spam-tier cap.
    pub max_call_duration_secs: u64,
    /// Graceful wrap copy spoken once when the duration cap fires (T-076).
    pub wrap_message: String,
}

/// Per-mode copy overrides (T-031); unset fields inherit the base config.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModeCopy {
    /// Overrides [`Config::silence_prompt_secs`] for this mode.
    pub silence_prompt_secs: Option<u64>,
    /// Overrides [`Config::silence_prompt`] for this mode.
    pub silence_prompt: Option<String>,
    /// Overrides [`Config::fillers`] for this mode.
    pub fillers: Option<Vec<String>>,
}

/// Fully resolved gateway configuration (code defaults + applied layers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Hard cap on call duration in seconds (MEMORY §4: 5-minute cap).
    pub max_call_duration_secs: u64,
    /// Tighter cap in seconds for spam-flagged callers (T-076).
    pub spam_max_call_duration_secs: u64,
    /// Graceful wrap copy spoken when the duration cap fires (T-076).
    pub wrap_message: String,
    /// Silence duration before the agent prompts the caller.
    pub silence_prompt_secs: u64,
    /// Gentle prompt spoken after caller silence (T-031).
    pub silence_prompt: String,
    /// Greeting text; must carry the consent line (ADR-009).
    pub greeting: String,
    /// Filler phrase bank spoken while a provider swap/gap is in flight.
    pub fillers: Vec<String>,
    /// Per-mode copy overrides keyed by mode name (T-031).
    pub mode_copy: BTreeMap<String, ModeCopy>,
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
    /// Latency watchdog rolling p95 budget in milliseconds (T-052).
    pub watchdog_budget_ms: u64,
    /// Continuous over-budget duration before watchdog pass-through engages (T-052).
    pub watchdog_sustain_secs: u64,
    /// Latency watchdog rolling window capacity in samples (T-052).
    pub watchdog_window: usize,
    /// Seconds to wait for the owner app leg to join before fail-open (T-049).
    pub transfer_leg_join_timeout_secs: u64,
    /// Caller-facing announce line when the owner leg never joins (T-049).
    pub transfer_fail_open_message: String,
    /// Maximum words in the private owner whisper briefing (T-050).
    pub briefing_max_words: usize,
}

impl Config {
    /// Code-default configuration (lowest priority layer).
    pub fn code_defaults() -> Self {
        Self {
            max_call_duration_secs: DEFAULT_MAX_CALL_DURATION_SECS,
            spam_max_call_duration_secs: DEFAULT_SPAM_MAX_CALL_DURATION_SECS,
            wrap_message: DEFAULT_WRAP_MESSAGE.to_owned(),
            silence_prompt_secs: DEFAULT_SILENCE_PROMPT_SECS,
            silence_prompt: DEFAULT_SILENCE_PROMPT.to_owned(),
            greeting: DEFAULT_GREETING.to_owned(),
            fillers: default_fillers(),
            mode_copy: BTreeMap::new(),
            sentence_max_chars: DEFAULT_SENTENCE_MAX_CHARS,
            vad_threshold_milli: DEFAULT_VAD_THRESHOLD_MILLI,
            vad_min_speech_ms: DEFAULT_VAD_MIN_SPEECH_MS,
            vad_endpoint_silence_ms: DEFAULT_VAD_ENDPOINT_SILENCE_MS,
            vad_model_path: None,
            watchdog_budget_ms: crate::watchdog::BUDGET_MS,
            watchdog_sustain_secs: crate::watchdog::DEFAULT_SUSTAIN_SECS,
            watchdog_window: crate::watchdog::DEFAULT_WINDOW,
            transfer_leg_join_timeout_secs: crate::transfer::DEFAULT_LEG_JOIN_TIMEOUT_SECS,
            transfer_fail_open_message: crate::transfer::DEFAULT_FAIL_OPEN_MESSAGE.to_owned(),
            briefing_max_words: crate::whisper::DEFAULT_MAX_WORDS,
        }
    }

    /// Builds the latency watchdog configuration from the resolved config (T-052).
    pub fn watchdog_config(&self) -> crate::watchdog::Config {
        crate::watchdog::Config {
            budget_ms: self.watchdog_budget_ms,
            window: self.watchdog_window,
            sustain: std::time::Duration::from_secs(self.watchdog_sustain_secs),
        }
    }

    /// Builds the takeover transfer configuration from the resolved config (T-049).
    pub fn transfer_config(&self) -> crate::transfer::Config {
        crate::transfer::Config {
            leg_join_timeout: std::time::Duration::from_secs(self.transfer_leg_join_timeout_secs),
            fail_open_message: self.transfer_fail_open_message.clone(),
        }
    }

    /// Builds the whisper-briefing configuration from the resolved config (T-050).
    pub fn whisper_config(&self) -> crate::whisper::Config {
        crate::whisper::Config {
            max_words: self.briefing_max_words.max(1),
        }
    }

    /// Applies a higher-priority overlay on top of this configuration.
    pub fn apply(&mut self, overlay: &Overlay) {
        if let Some(v) = overlay.max_call_duration_secs {
            self.max_call_duration_secs = v;
        }
        if let Some(v) = overlay.spam_max_call_duration_secs {
            self.spam_max_call_duration_secs = v;
        }
        if let Some(v) = &overlay.wrap_message {
            self.wrap_message = v.clone();
        }
        if let Some(v) = overlay.silence_prompt_secs {
            self.silence_prompt_secs = v;
        }
        if let Some(v) = &overlay.silence_prompt {
            self.silence_prompt = v.clone();
        }
        if let Some(v) = &overlay.greeting {
            self.greeting = v.clone();
        }
        if let Some(v) = &overlay.filler {
            self.fillers = vec![v.clone()];
        }
        if let Some(v) = &overlay.fillers {
            self.fillers = v.clone();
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
        if let Some(v) = overlay.watchdog_budget_ms {
            self.watchdog_budget_ms = v;
        }
        if let Some(v) = overlay.watchdog_sustain_secs {
            self.watchdog_sustain_secs = v;
        }
        if let Some(v) = overlay.watchdog_window {
            self.watchdog_window = v;
        }
        if let Some(v) = overlay.transfer_leg_join_timeout_secs {
            self.transfer_leg_join_timeout_secs = v;
        }
        if let Some(v) = &overlay.transfer_fail_open_message {
            self.transfer_fail_open_message = v.clone();
        }
        if let Some(v) = overlay.briefing_max_words {
            self.briefing_max_words = v;
        }
        for (mode, overlay) in &overlay.mode_copy {
            let entry = self.mode_copy.entry(mode.clone()).or_default();
            if let Some(v) = overlay.silence_prompt_secs {
                entry.silence_prompt_secs = Some(v);
            }
            if let Some(v) = &overlay.silence_prompt {
                entry.silence_prompt = Some(v.clone());
            }
            if let Some(v) = &overlay.fillers {
                entry.fillers = Some(v.clone());
            }
        }
    }

    /// Resolves the voice copy for `mode`: base config plus optional
    /// [`Config::mode_copy`] override. Blank copy and empty banks fall back to
    /// the base/default copy so callers never get dead air (T-031).
    pub fn copy_for(&self, mode: Option<&str>) -> CopyDeck {
        let base_fillers = clean_fillers(&self.fillers);
        let base_prompt = self.silence_prompt.trim();
        let base_wrap = self.wrap_message.trim();
        let is_spam =
            mode.is_some_and(|name| name.trim().eq_ignore_ascii_case(policy::SPAM_MODE_NAME));
        let mut copy = CopyDeck {
            silence_prompt_secs: self.silence_prompt_secs,
            silence_prompt: if base_prompt.is_empty() {
                DEFAULT_SILENCE_PROMPT.to_owned()
            } else {
                base_prompt.to_owned()
            },
            fillers: if base_fillers.is_empty() {
                default_fillers()
            } else {
                base_fillers
            },
            max_call_duration_secs: if is_spam {
                self.spam_max_call_duration_secs
            } else {
                self.max_call_duration_secs
            },
            wrap_message: if base_wrap.is_empty() {
                DEFAULT_WRAP_MESSAGE.to_owned()
            } else {
                base_wrap.to_owned()
            },
        };
        if let Some(overlay) = mode.and_then(|name| self.mode_copy.get(name)) {
            if let Some(v) = overlay.silence_prompt_secs {
                copy.silence_prompt_secs = v;
            }
            if let Some(v) = &overlay.silence_prompt {
                let prompt = v.trim();
                if !prompt.is_empty() {
                    copy.silence_prompt = prompt.to_owned();
                }
            }
            if let Some(v) = &overlay.fillers {
                let cleaned = clean_fillers(v);
                if !cleaned.is_empty() {
                    copy.fillers = cleaned;
                }
            }
        }
        copy
    }
}

fn clean_fillers(fillers: &[String]) -> Vec<String> {
    fillers
        .iter()
        .map(|phrase| phrase.trim())
        .filter(|phrase| !phrase.is_empty())
        .map(str::to_owned)
        .collect()
}

fn default_fillers() -> Vec<String> {
    DEFAULT_FILLERS
        .iter()
        .map(|phrase| (*phrase).to_owned())
        .collect()
}

/// A partial configuration layer. Unknown keys are rejected so secrets or
/// typos cannot silently enter config files.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overlay {
    /// Overrides [`Config::max_call_duration_secs`].
    pub max_call_duration_secs: Option<u64>,
    /// Overrides [`Config::spam_max_call_duration_secs`] (T-076).
    pub spam_max_call_duration_secs: Option<u64>,
    /// Overrides [`Config::wrap_message`] (T-076).
    pub wrap_message: Option<String>,
    /// Overrides [`Config::silence_prompt_secs`].
    pub silence_prompt_secs: Option<u64>,
    /// Overrides [`Config::silence_prompt`].
    pub silence_prompt: Option<String>,
    /// Overrides [`Config::greeting`].
    pub greeting: Option<String>,
    /// Legacy single filler (T-023); maps to a one-phrase bank unless
    /// [`Overlay::fillers`] is also set in this layer (the bank wins).
    pub filler: Option<String>,
    /// Overrides [`Config::fillers`].
    pub fillers: Option<Vec<String>>,
    /// Per-mode copy overrides merged over [`Config::mode_copy`].
    #[serde(default)]
    pub mode_copy: BTreeMap<String, ModeCopy>,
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
    /// Overrides [`Config::watchdog_budget_ms`] (T-052).
    pub watchdog_budget_ms: Option<u64>,
    /// Overrides [`Config::watchdog_sustain_secs`] (T-052).
    pub watchdog_sustain_secs: Option<u64>,
    /// Overrides [`Config::watchdog_window`] (T-052).
    pub watchdog_window: Option<usize>,
    /// Overrides [`Config::transfer_leg_join_timeout_secs`] (T-049).
    pub transfer_leg_join_timeout_secs: Option<u64>,
    /// Overrides [`Config::transfer_fail_open_message`] (T-049).
    pub transfer_fail_open_message: Option<String>,
    /// Overrides [`Config::briefing_max_words`] (T-050).
    pub briefing_max_words: Option<usize>,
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
            ..Overlay::default()
        }
    }

    #[test]
    fn code_defaults_match_hard_constraints() {
        let c = Config::code_defaults();
        assert_eq!(c.max_call_duration_secs, 300);
        assert_eq!(c.spam_max_call_duration_secs, 60);
        assert_eq!(c.wrap_message, DEFAULT_WRAP_MESSAGE);
        assert_eq!(c.wrap_message, policy::DEFAULT_WRAP_MESSAGE);
        assert_eq!(c.silence_prompt_secs, 5);
        assert_eq!(c.silence_prompt, DEFAULT_SILENCE_PROMPT);
        assert_eq!(c.fillers, default_fillers());
        assert_eq!(c.fillers, DEFAULT_FILLERS);
        assert!(c.mode_copy.is_empty());
        assert_eq!(c.sentence_max_chars, DEFAULT_SENTENCE_MAX_CHARS);
        assert_eq!(c.vad_threshold_milli, 500);
        assert_eq!(c.vad_min_speech_ms, 64);
        assert_eq!(c.vad_endpoint_silence_ms, 224);
        assert_eq!(c.vad_model_path, None);
        assert_eq!(c.watchdog_budget_ms, 3000);
        assert_eq!(c.watchdog_sustain_secs, 120);
        assert_eq!(c.watchdog_window, 100);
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
        assert_eq!(resolved.fillers, default_fillers());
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
    fn watchdog_overlay_applies_and_builds_config() {
        let resolved = resolve(&[Overlay {
            watchdog_budget_ms: Some(2500),
            watchdog_sustain_secs: Some(60),
            watchdog_window: Some(50),
            ..Overlay::default()
        }]);
        let watchdog = resolved.watchdog_config();
        assert_eq!(watchdog.budget_ms, 2500);
        assert_eq!(watchdog.sustain, std::time::Duration::from_secs(60));
        assert_eq!(watchdog.window, 50);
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
    fn filler_bank_overlay_and_legacy_filler_alias() {
        let bank = resolve(&[Overlay {
            fillers: Some(vec!["one".to_owned(), "two".to_owned()]),
            ..Overlay::default()
        }]);
        assert_eq!(bank.fillers, vec!["one", "two"]);

        let legacy = resolve(&[Overlay {
            filler: Some("ek pal".to_owned()),
            ..Overlay::default()
        }]);
        assert_eq!(legacy.fillers, vec!["ek pal"]);

        let both = resolve(&[Overlay {
            filler: Some("legacy".to_owned()),
            fillers: Some(vec!["bank".to_owned()]),
            ..Overlay::default()
        }]);
        assert_eq!(both.fillers, vec!["bank"]);
    }

    #[test]
    fn mode_copy_overrides_copy_and_inherits_base() {
        let parsed = Overlay::from_toml(
            r#"
silence_prompt_secs = 4
silence_prompt = "base prompt"
fillers = ["base one", "base two"]

[mode_copy.interview]
silence_prompt_secs = 7
silence_prompt = "interview prompt"
fillers = ["interview filler"]
"#,
        );
        assert!(parsed.is_ok());
        let Ok(overlay) = parsed else {
            return;
        };
        let resolved = resolve(&[overlay]);
        let base = resolved.copy_for(None);
        assert_eq!(base.silence_prompt_secs, 4);
        assert_eq!(base.silence_prompt, "base prompt");
        assert_eq!(base.fillers, vec!["base one", "base two"]);

        let interview = resolved.copy_for(Some("interview"));
        assert_eq!(interview.silence_prompt_secs, 7);
        assert_eq!(interview.silence_prompt, "interview prompt");
        assert_eq!(interview.fillers, vec!["interview filler"]);

        let normal = resolved.copy_for(Some("normal"));
        assert_eq!(normal, base);
    }

    #[test]
    fn duration_cap_spam_tier_and_wrap_overlay_apply() {
        let resolved = resolve(&[Overlay {
            max_call_duration_secs: Some(240),
            spam_max_call_duration_secs: Some(45),
            wrap_message: Some("Samay poora hua. Dhanyavaad!".to_owned()),
            ..Overlay::default()
        }]);
        let normal = resolved.copy_for(Some("normal"));
        assert_eq!(normal.max_call_duration_secs, 240);
        assert_eq!(normal.wrap_message, "Samay poora hua. Dhanyavaad!");
        let spam = resolved.copy_for(Some("spam"));
        assert_eq!(spam.max_call_duration_secs, 45);
        assert_eq!(spam.wrap_message, normal.wrap_message);
        assert_eq!(resolved.copy_for(None).max_call_duration_secs, 240);

        let fallback = resolve(&[Overlay {
            wrap_message: Some("   ".to_owned()),
            ..Overlay::default()
        }]);
        assert_eq!(
            fallback.copy_for(Some("spam")).wrap_message,
            DEFAULT_WRAP_MESSAGE
        );
        assert_eq!(fallback.copy_for(Some("spam")).max_call_duration_secs, 60);
    }

    #[test]
    fn mode_copy_layers_merge_fields_per_mode() {
        let mode_defaults = Overlay {
            mode_copy: BTreeMap::from([(
                "normal".to_owned(),
                ModeCopy {
                    silence_prompt: Some("mode prompt".to_owned()),
                    ..ModeCopy::default()
                },
            )]),
            ..Overlay::default()
        };
        let tenant = Overlay {
            mode_copy: BTreeMap::from([(
                "normal".to_owned(),
                ModeCopy {
                    fillers: Some(vec!["tenant filler".to_owned()]),
                    ..ModeCopy::default()
                },
            )]),
            ..Overlay::default()
        };
        let resolved = resolve(&[mode_defaults, tenant]);
        let copy = resolved.copy_for(Some("normal"));
        assert_eq!(copy.silence_prompt, "mode prompt");
        assert_eq!(copy.fillers, vec!["tenant filler"]);
        assert_eq!(copy.silence_prompt_secs, 5);
    }

    #[test]
    fn blank_copy_and_empty_banks_fall_back_to_defaults() {
        let resolved = resolve(&[Overlay {
            silence_prompt: Some("   ".to_owned()),
            fillers: Some(vec!["  ".to_owned(), String::new()]),
            mode_copy: BTreeMap::from([(
                "normal".to_owned(),
                ModeCopy {
                    silence_prompt: Some(" ".to_owned()),
                    fillers: Some(Vec::new()),
                    ..ModeCopy::default()
                },
            )]),
            ..Overlay::default()
        }]);
        let copy = resolved.copy_for(Some("normal"));
        assert_eq!(copy.silence_prompt, DEFAULT_SILENCE_PROMPT);
        assert_eq!(copy.fillers, default_fillers());
        assert_eq!(copy.silence_prompt_secs, 5);
    }

    #[test]
    fn mode_copy_rejects_unknown_keys() {
        let err = Overlay::from_toml("[mode_copy.normal]\nfiller = \"typo\"\n");
        assert!(matches!(err, Err(Error::Parse(_))));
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

    #[test]
    fn transfer_config_defaults_and_overlay_override() {
        let defaults = Config::code_defaults().transfer_config();
        assert_eq!(
            defaults.leg_join_timeout,
            std::time::Duration::from_secs(20)
        );
        assert_eq!(defaults.fail_open_message, "connect nahi ho pa raha");

        let resolved = resolve(&[Overlay {
            transfer_leg_join_timeout_secs: Some(5),
            transfer_fail_open_message: Some("line busy hai, message boliye".to_owned()),
            ..Overlay::default()
        }]);
        let transfer = resolved.transfer_config();
        assert_eq!(transfer.leg_join_timeout, std::time::Duration::from_secs(5));
        assert_eq!(transfer.fail_open_message, "line busy hai, message boliye");

        let whisper_defaults = Config::code_defaults().whisper_config();
        assert_eq!(
            whisper_defaults.max_words,
            crate::whisper::DEFAULT_MAX_WORDS
        );
        let whisper = resolve(&[Overlay {
            briefing_max_words: Some(12),
            ..Overlay::default()
        }])
        .whisper_config();
        assert_eq!(whisper.max_words, 12);
        let clamped = resolve(&[Overlay {
            briefing_max_words: Some(0),
            ..Overlay::default()
        }])
        .whisper_config();
        assert_eq!(clamped.max_words, 1);
    }
}
