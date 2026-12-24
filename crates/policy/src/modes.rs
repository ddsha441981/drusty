//! Mode configuration objects, registry and hot-reload (T-039; ADR-016).
//!
//! A mode is a config row per tenant: system prompt, TTS voice, rate,
//! language mix, policy and context card. [`ModeKind`] maps the eight known
//! config names to typed variants for exhaustive matches elsewhere, while the
//! registry keys snapshots by config `name` so a new mode row needs no code
//! change. [`ModeRegistry`] broadcasts immutable snapshots over
//! `tokio::watch`; a reload validates the whole candidate set before swapping,
//! so a malformed row never replaces the active config.

use std::collections::BTreeMap;
use std::fmt;

use ports::pii_vault::TenantId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Row};
use thiserror::Error;
use tokio::sync::watch;

/// Maximum mode config name length.
const MAX_NAME_CHARS: usize = 32;
/// Maximum system prompt length (characters).
const MAX_PROMPT_CHARS: usize = 16_000;
/// Maximum voice identifier length (characters).
const MAX_VOICE_CHARS: usize = 128;
/// Maximum persona name length (characters).
const MAX_PERSONA_NAME_CHARS: usize = 64;
/// Maximum context card length (characters).
const MAX_CONTEXT_CARD_CHARS: usize = 4_000;
/// Minimum accepted speech rate multiplier.
pub const MIN_RATE: f64 = 0.5;
/// Maximum accepted speech rate multiplier.
pub const MAX_RATE: f64 = 2.0;
/// Default caller-history summaries injected into the prompt (T-046).
pub const DEFAULT_CALLER_MEMORY_DEPTH: u8 = 2;
/// Maximum caller-history summaries a mode may inject (T-046).
pub const MAX_CALLER_MEMORY_DEPTH: u8 = 5;
/// Default persona display name for modes (T-063).
pub const DEFAULT_PERSONA_NAME: &str = "drusty";

/// Known mode kinds (ADR-016's eight requested modes).
///
/// `as_str` is the canonical config-row name; `from_name` maps config names
/// back for exhaustive matches (`match kind { ... }`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModeKind {
    /// Default neutral screening mode.
    Normal,
    /// Unknown caller — strictest privacy, zero personal details.
    Anonymous,
    /// HR / interview mode.
    Interview,
    /// Family mode.
    Family,
    /// Friend mode.
    Friend,
    /// Girlfriend persona mode (Tier-3, placeholder prompt for now).
    Girlfriend,
    /// Fallback "other" mode (Tier-3, placeholder prompt for now).
    Other,
    /// Spam / nuisance handling (Tier-3, placeholder prompt for now).
    Spam,
}

impl ModeKind {
    /// Every known mode kind, in seed order (exhaustive — for table tests).
    pub const ALL: [Self; 8] = [
        Self::Normal,
        Self::Anonymous,
        Self::Interview,
        Self::Family,
        Self::Friend,
        Self::Girlfriend,
        Self::Other,
        Self::Spam,
    ];

    /// Canonical lowercase config-row name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Anonymous => "anonymous",
            Self::Interview => "interview",
            Self::Family => "family",
            Self::Friend => "friend",
            Self::Girlfriend => "girlfriend",
            Self::Other => "other",
            Self::Spam => "spam",
        }
    }

    /// Maps a config-row name to a known kind (`None` for custom mode rows).
    pub fn from_name(name: &str) -> Option<Self> {
        let kind = match name {
            "normal" => Self::Normal,
            "anonymous" => Self::Anonymous,
            "interview" => Self::Interview,
            "family" => Self::Family,
            "friend" => Self::Friend,
            "girlfriend" => Self::Girlfriend,
            "other" => Self::Other,
            "spam" => Self::Spam,
            _ => return None,
        };
        Some(kind)
    }
}

impl fmt::Display for ModeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<ModeKind> for domain_core::Mode {
    fn from(kind: ModeKind) -> Self {
        match kind {
            ModeKind::Normal => Self::Normal,
            ModeKind::Anonymous => Self::Anonymous,
            ModeKind::Interview => Self::Interview,
            ModeKind::Family => Self::Family,
            ModeKind::Friend => Self::Friend,
            ModeKind::Girlfriend => Self::Girlfriend,
            ModeKind::Other => Self::Other,
            ModeKind::Spam => Self::Spam,
        }
    }
}

impl From<domain_core::Mode> for ModeKind {
    fn from(mode: domain_core::Mode) -> Self {
        match mode {
            domain_core::Mode::Normal => Self::Normal,
            domain_core::Mode::Anonymous => Self::Anonymous,
            domain_core::Mode::Interview => Self::Interview,
            domain_core::Mode::Family => Self::Family,
            domain_core::Mode::Friend => Self::Friend,
            domain_core::Mode::Girlfriend => Self::Girlfriend,
            domain_core::Mode::Other => Self::Other,
            domain_core::Mode::Spam => Self::Spam,
        }
    }
}

/// Supported language mixes for mode prompts/voice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LanguageMix {
    /// Hindi + English code-mixed (default Hinglish).
    Hinglish,
    /// Hindi-dominant.
    Hindi,
    /// English.
    English,
}

impl LanguageMix {
    /// Canonical config-row / JSON string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hinglish => "hinglish",
            Self::Hindi => "hindi",
            Self::English => "english",
        }
    }

    /// Parses a config-row language mix string.
    pub fn parse(raw: &str) -> Result<Self, ModeError> {
        let mix = match raw {
            "hinglish" => Self::Hinglish,
            "hindi" => Self::Hindi,
            "english" => Self::English,
            _ => return Err(ModeError::InvalidLanguageMix),
        };
        Ok(mix)
    }
}

impl fmt::Display for LanguageMix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<LanguageMix> for ports::tts::Language {
    fn from(mix: LanguageMix) -> Self {
        match mix {
            LanguageMix::Hinglish => Self::Hinglish,
            LanguageMix::Hindi => Self::Hindi,
            LanguageMix::English => Self::English,
        }
    }
}

/// How much owner detail the agent may share in a mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetailSharing {
    /// Share no personal details (Anonymous/Spam).
    None,
    /// State only what the availability config says (ADR-008).
    AvailabilityOnly,
    /// Share details from the mode context card (owner-configured modes).
    Full,
}

/// Transfer allowance for a mode (ADR-007: no auto-transfer value exists).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferMode {
    /// Transfer requests go to the owner for approval only.
    OwnerApproval,
    /// Transfer is not offered in this mode.
    Never,
}

/// Validated mode policy schema (stored as JSONB in `modes.policy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModePolicy {
    /// Owner-detail sharing policy for the mode.
    pub detail_sharing: DetailSharing,
    /// Transfer policy; no automatic-dial variant exists (ADR-007).
    pub transfer: TransferMode,
    /// Whether the agent may take a message.
    pub take_message: bool,
    /// Whether the agent may offer/record a callback slot.
    pub schedule_callback: bool,
    /// How many recent caller-history summaries are injected into the prompt;
    /// `0` disables caller memory for the mode (default 2; T-046).
    #[serde(default = "default_caller_memory_depth")]
    pub caller_memory_depth: u8,
}

fn default_caller_memory_depth() -> u8 {
    DEFAULT_CALLER_MEMORY_DEPTH
}

impl ModePolicy {
    /// Parses a policy JSON value against the strict schema: unknown fields,
    /// missing required fields and unknown enum values are rejected.
    pub fn from_json(value: &Value) -> Result<Self, ModeError> {
        serde_json::from_value(value.clone()).map_err(|_| ModeError::InvalidPolicy)
    }

    /// Validates policy invariants after parsing.
    pub fn validate(&self) -> Result<(), ModeError> {
        // ADR-007: availability-only claims are enforced by the prompt hard
        // rule; policy only carries the remaining explicit switches.
        if self.caller_memory_depth > MAX_CALLER_MEMORY_DEPTH {
            return Err(ModeError::InvalidPolicy);
        }
        Ok(())
    }
}

/// Mode configuration object stored per tenant.
#[derive(Debug, Clone)]
pub struct ModeConfig {
    /// Config-row key (lowercase slug; known names match [`ModeKind`]).
    pub name: String,
    /// Display name the assistant uses for this mode (T-063).
    pub persona_name: String,
    /// System prompt for the brain.
    pub system_prompt: String,
    /// TTS voice identifier passed to the voice adapter.
    pub voice: String,
    /// Speech rate multiplier (0.5–2.0).
    pub rate: f64,
    /// Language mix for prompt/voice.
    pub language_mix: LanguageMix,
    /// Validated policy schema.
    pub policy: ModePolicy,
    /// Context card injected into the prompt (scrubbed, no raw PII).
    pub context_card: String,
}

impl ModeConfig {
    /// Creates and validates a mode config object with the default
    /// [`DEFAULT_PERSONA_NAME`]; use a struct literal + [`Self::validate`]
    /// to load a stored persona name.
    pub fn new(
        name: impl Into<String>,
        system_prompt: impl Into<String>,
        voice: impl Into<String>,
        rate: f64,
        language_mix: LanguageMix,
        policy: ModePolicy,
        context_card: impl Into<String>,
    ) -> Result<Self, ModeError> {
        let config = Self {
            name: name.into(),
            persona_name: DEFAULT_PERSONA_NAME.to_owned(),
            system_prompt: system_prompt.into(),
            voice: voice.into(),
            rate,
            language_mix,
            policy,
            context_card: context_card.into(),
        };
        config.validate()?;
        Ok(config)
    }

    /// Validates required fields, lengths, name slug and rate bounds.
    pub fn validate(&self) -> Result<(), ModeError> {
        if !is_valid_name(&self.name) {
            return Err(ModeError::InvalidName);
        }
        validate_required("persona_name", &self.persona_name, MAX_PERSONA_NAME_CHARS)?;
        validate_required("system_prompt", &self.system_prompt, MAX_PROMPT_CHARS)?;
        validate_required("voice", &self.voice, MAX_VOICE_CHARS)?;
        validate_required("context_card", &self.context_card, MAX_CONTEXT_CARD_CHARS)?;
        if !self.rate.is_finite() || self.rate < MIN_RATE || self.rate > MAX_RATE {
            return Err(ModeError::InvalidRate);
        }
        self.policy.validate()
    }

    /// Returns the known [`ModeKind`] for this config name, if it is one of
    /// the eight standard modes (`None` for config-only custom rows).
    pub fn kind(&self) -> Option<ModeKind> {
        ModeKind::from_name(&self.name)
    }

    /// Stable prompt version key for this config (T-058): changes whenever
    /// the prompt text (`system_prompt` or `context_card`) changes.
    pub fn prompt_version(&self) -> String {
        prompt_version(&self.system_prompt, &self.context_card)
    }

    /// Builds provider-neutral TTS parameters from this mode's voice, rate and
    /// language mix (T-028). The adapter applies changes on the next sentence.
    pub fn tts_params(&self) -> ports::tts::VoiceParams {
        ports::tts::VoiceParams::new(self.voice.clone(), self.language_mix.into(), self.rate)
    }
}

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Stable prompt version key: 16 lowercase hex chars of FNV-1a 64 over the
/// prompt text (`system_prompt`, unit separator, `context_card`).
///
/// Feedback stats are keyed by this version (T-058), so editing either
/// prompt field yields a new key while voice/rate/policy edits do not.
/// `prompt_version("", "")` is the sentinel for a call whose mode has no
/// config row (valid configs always have non-empty prompts).
pub fn prompt_version(system_prompt: &str, context_card: &str) -> String {
    let mut hash = FNV_OFFSET_BASIS;
    let parts = [system_prompt.as_bytes(), &[0x1f], context_card.as_bytes()];
    for chunk in parts {
        for byte in chunk {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
    }
    format!("{hash:016x}")
}

fn validate_required(field: &'static str, value: &str, max_chars: usize) -> Result<(), ModeError> {
    if value.trim().is_empty() {
        return Err(ModeError::EmptyField(field));
    }
    if value.chars().count() > max_chars {
        return Err(ModeError::FieldTooLong(field));
    }
    Ok(())
}

fn is_valid_name(name: &str) -> bool {
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-')
}

/// Errors from mode config validation, parsing, registry reload or storage.
#[derive(Debug, Error)]
pub enum ModeError {
    /// Mode name was not a lowercase slug (1–32 chars).
    #[error("mode name must be a lowercase slug (1-32 chars)")]
    InvalidName,
    /// A required mode field was empty/whitespace.
    #[error("required mode field is empty: {0}")]
    EmptyField(&'static str),
    /// A mode field exceeded its input cap.
    #[error("mode field is too long: {0}")]
    FieldTooLong(&'static str),
    /// Speech rate was non-finite or outside 0.5..=2.0.
    #[error("mode rate must be finite and within 0.5..=2.0")]
    InvalidRate,
    /// Language mix string was not a supported value.
    #[error("unsupported language mix")]
    InvalidLanguageMix,
    /// Policy JSON did not match the strict mode policy schema.
    #[error("mode policy does not match schema")]
    InvalidPolicy,
    /// Two configs shared the same name.
    #[error("duplicate mode name")]
    DuplicateMode,
    /// Postgres query failed while loading mode rows.
    #[error("mode storage error: {0}")]
    Db(#[from] sqlx::Error),
}

/// Immutable resolved set of mode configs, keyed by config name.
#[derive(Debug, Clone, Default)]
pub struct ModeSnapshot {
    configs: BTreeMap<String, ModeConfig>,
}

impl ModeSnapshot {
    /// Looks up a known mode kind by its canonical config name.
    pub fn get(&self, kind: ModeKind) -> Option<&ModeConfig> {
        self.configs.get(kind.as_str())
    }

    /// Looks up any configured mode by config-row name (including custom rows).
    pub fn get_by_name(&self, name: &str) -> Option<&ModeConfig> {
        self.configs.get(name)
    }

    /// Number of configured modes in this snapshot.
    pub fn len(&self) -> usize {
        self.configs.len()
    }

    /// True when no modes are configured for the tenant.
    pub fn is_empty(&self) -> bool {
        self.configs.is_empty()
    }

    /// Config names in deterministic (sorted) order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.configs.keys().map(String::as_str)
    }

    /// All mode configs in deterministic order.
    pub fn iter(&self) -> impl Iterator<Item = &ModeConfig> {
        self.configs.values()
    }
}

/// Hot-reloadable mode registry backed by `tokio::watch`.
#[derive(Clone)]
pub struct ModeRegistry {
    tx: watch::Sender<std::sync::Arc<ModeSnapshot>>,
}

impl ModeRegistry {
    /// Builds a registry from configs; validates every entry and rejects
    /// duplicate names before broadcasting the initial snapshot.
    pub fn new(configs: impl IntoIterator<Item = ModeConfig>) -> Result<Self, ModeError> {
        let snapshot = build_snapshot(configs)?;
        let (tx, _rx) = watch::channel(std::sync::Arc::new(snapshot));
        Ok(Self { tx })
    }

    /// Loads the tenant's enabled mode rows and builds a registry (factory).
    pub async fn from_db(pool: &PgPool, tenant: TenantId) -> Result<Self, ModeError> {
        let configs = load_configs(pool, tenant).await?;
        Self::new(configs)
    }

    /// Current immutable snapshot.
    pub fn current(&self) -> std::sync::Arc<ModeSnapshot> {
        self.tx.borrow().clone()
    }

    /// Subscribes to reload notifications.
    pub fn subscribe(&self) -> watch::Receiver<std::sync::Arc<ModeSnapshot>> {
        self.tx.subscribe()
    }

    /// Validates and swaps in a new snapshot, broadcasting it to subscribers.
    /// On validation error the current snapshot is left untouched.
    pub fn reload(
        &self,
        configs: impl IntoIterator<Item = ModeConfig>,
    ) -> Result<std::sync::Arc<ModeSnapshot>, ModeError> {
        let snapshot = std::sync::Arc::new(build_snapshot(configs)?);
        tracing::info!(
            event = "modes_reloaded",
            count = snapshot.len(),
            "mode registry reloaded"
        );
        let _ = self.tx.send_replace(snapshot.clone());
        Ok(snapshot)
    }
}

/// Waits for the next registry reload and returns the new snapshot.
pub async fn next_change(
    rx: &mut watch::Receiver<std::sync::Arc<ModeSnapshot>>,
) -> Option<std::sync::Arc<ModeSnapshot>> {
    rx.changed().await.ok()?;
    Some(rx.borrow_and_update().clone())
}

fn build_snapshot(
    configs: impl IntoIterator<Item = ModeConfig>,
) -> Result<ModeSnapshot, ModeError> {
    let mut map = BTreeMap::new();
    for config in configs {
        config.validate()?;
        if map.contains_key(&config.name) {
            return Err(ModeError::DuplicateMode);
        }
        map.insert(config.name.clone(), config);
    }
    Ok(ModeSnapshot { configs: map })
}

/// Loads the tenant's enabled mode rows from Postgres.
///
/// Rows are validated (`ModeConfig::new`); malformed policy JSON fails with
/// [`ModeError::InvalidPolicy`] rather than silently dropping a mode.
pub async fn load_configs(pool: &PgPool, tenant: TenantId) -> Result<Vec<ModeConfig>, ModeError> {
    let rows = sqlx::query(
        "SELECT name, persona_name, system_prompt, voice, rate, language_mix, \
         policy::text AS policy, context_card FROM modes \
         WHERE tenant_id = $1::uuid AND enabled ORDER BY name",
    )
    .bind(tenant.as_uuid().to_string())
    .fetch_all(pool)
    .await?;
    let mut configs = Vec::with_capacity(rows.len());
    for row in rows {
        let name: String = row.try_get("name")?;
        let persona_name: String = row.try_get("persona_name")?;
        let system_prompt: String = row.try_get("system_prompt")?;
        let voice: String = row.try_get("voice")?;
        let rate: f64 = row.try_get("rate")?;
        let language_raw: String = row.try_get("language_mix")?;
        let policy_text: String = row.try_get("policy")?;
        let context_card: String = row.try_get("context_card")?;
        let language_mix = LanguageMix::parse(&language_raw)?;
        let policy_value: Value =
            serde_json::from_str(&policy_text).map_err(|_| ModeError::InvalidPolicy)?;
        let policy = ModePolicy::from_json(&policy_value)?;
        let config = ModeConfig {
            name,
            persona_name,
            system_prompt,
            voice,
            rate,
            language_mix,
            policy,
            context_card,
        };
        config.validate()?;
        configs.push(config);
    }
    Ok(configs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(detail_sharing: DetailSharing, transfer: TransferMode) -> ModePolicy {
        ModePolicy {
            detail_sharing,
            transfer,
            take_message: true,
            schedule_callback: true,
            caller_memory_depth: DEFAULT_CALLER_MEMORY_DEPTH,
        }
    }

    fn config(name: &str, prompt: &str) -> ModeConfig {
        ModeConfig {
            name: name.to_owned(),
            persona_name: "drusty".to_owned(),
            system_prompt: prompt.to_owned(),
            voice: "hinglish-neutral".to_owned(),
            rate: 1.0,
            language_mix: LanguageMix::Hinglish,
            policy: policy(DetailSharing::AvailabilityOnly, TransferMode::OwnerApproval),
            context_card: "Owner availability: {{availability}}.".to_owned(),
        }
    }

    #[test]
    fn mode_kind_names_roundtrip_and_map_to_domain_mode() {
        for kind in ModeKind::ALL {
            assert_eq!(ModeKind::from_name(kind.as_str()), Some(kind));
            let domain: domain_core::Mode = kind.into();
            assert_eq!(ModeKind::from(domain), kind);
        }
        assert_eq!(ModeKind::from_name("doctor"), None);
        assert_eq!(ModeKind::Normal.to_string(), "normal");
    }

    #[test]
    fn policy_parses_valid_schema_and_rejects_malformed() {
        let valid = serde_json::json!({
            "detail_sharing": "none",
            "transfer": "owner_approval",
            "take_message": true,
            "schedule_callback": false
        });
        let parsed = ModePolicy::from_json(&valid);
        assert!(parsed.is_ok());
        if let Ok(policy) = parsed {
            assert_eq!(policy.detail_sharing, DetailSharing::None);
            assert_eq!(policy.transfer, TransferMode::OwnerApproval);
            assert_eq!(policy.caller_memory_depth, DEFAULT_CALLER_MEMORY_DEPTH);
        }

        // T-046: explicit depth parses; 0 disables; out-of-range rejected.
        let depth_zero = serde_json::json!({
            "detail_sharing": "availability_only",
            "transfer": "owner_approval",
            "take_message": true,
            "schedule_callback": true,
            "caller_memory_depth": 0
        });
        let parsed_zero = ModePolicy::from_json(&depth_zero);
        assert!(matches!(&parsed_zero, Ok(policy) if policy.caller_memory_depth == 0));
        if let Ok(policy) = parsed_zero {
            assert!(policy.validate().is_ok());
        }
        let depth_too_deep = serde_json::json!({
            "detail_sharing": "availability_only",
            "transfer": "owner_approval",
            "take_message": true,
            "schedule_callback": true,
            "caller_memory_depth": MAX_CALLER_MEMORY_DEPTH + 1
        });
        let parsed_deep = ModePolicy::from_json(&depth_too_deep);
        assert!(matches!(
            &parsed_deep,
            Ok(policy) if policy.caller_memory_depth == MAX_CALLER_MEMORY_DEPTH + 1
        ));
        if let Ok(policy) = parsed_deep {
            assert!(matches!(policy.validate(), Err(ModeError::InvalidPolicy)));
        }

        let unknown_field = serde_json::json!({
            "detail_sharing": "none",
            "transfer": "owner_approval",
            "take_message": true,
            "schedule_callback": false,
            "auto_transfer": true
        });
        assert!(matches!(
            ModePolicy::from_json(&unknown_field),
            Err(ModeError::InvalidPolicy)
        ));

        let unknown_variant = serde_json::json!({
            "detail_sharing": "everything",
            "transfer": "owner_approval",
            "take_message": true,
            "schedule_callback": false
        });
        assert!(matches!(
            ModePolicy::from_json(&unknown_variant),
            Err(ModeError::InvalidPolicy)
        ));

        let missing_field = serde_json::json!({ "detail_sharing": "none" });
        assert!(matches!(
            ModePolicy::from_json(&missing_field),
            Err(ModeError::InvalidPolicy)
        ));

        let not_object = serde_json::json!("none");
        assert!(matches!(
            ModePolicy::from_json(&not_object),
            Err(ModeError::InvalidPolicy)
        ));
    }

    #[test]
    fn validation_rejects_bad_fields_and_rate() {
        let mut cfg = config("normal", "prompt");
        assert!(cfg.validate().is_ok());

        cfg.name = "Bad Name".to_owned();
        assert!(matches!(cfg.validate(), Err(ModeError::InvalidName)));
        cfg.name = "normal".to_owned();

        cfg.system_prompt = "   ".to_owned();
        assert!(matches!(
            cfg.validate(),
            Err(ModeError::EmptyField("system_prompt"))
        ));
        cfg.system_prompt = "prompt".to_owned();

        cfg.voice = String::new();
        assert!(matches!(
            cfg.validate(),
            Err(ModeError::EmptyField("voice"))
        ));
        cfg.voice = "v".to_owned();

        cfg.context_card = String::new();
        assert!(matches!(
            cfg.validate(),
            Err(ModeError::EmptyField("context_card"))
        ));
        cfg.context_card = "card".to_owned();

        cfg.persona_name = "  ".to_owned();
        assert!(matches!(
            cfg.validate(),
            Err(ModeError::EmptyField("persona_name"))
        ));
        cfg.persona_name = "x".repeat(65);
        assert!(matches!(
            cfg.validate(),
            Err(ModeError::FieldTooLong("persona_name"))
        ));
        cfg.persona_name = "drusty".to_owned();

        cfg.rate = 0.4;
        assert!(matches!(cfg.validate(), Err(ModeError::InvalidRate)));
        cfg.rate = 2.1;
        assert!(matches!(cfg.validate(), Err(ModeError::InvalidRate)));
        cfg.rate = f64::NAN;
        assert!(matches!(cfg.validate(), Err(ModeError::InvalidRate)));
        cfg.rate = 1.5;
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn registry_rejects_duplicates_and_lookup_works() {
        let a = config("normal", "normal prompt");
        let b = config("normal", "duplicate");
        assert!(matches!(
            ModeRegistry::new(vec![a.clone(), b]),
            Err(ModeError::DuplicateMode)
        ));
        let built = ModeRegistry::new(vec![a]);
        assert!(built.is_ok());
        if let Ok(registry) = built {
            let snapshot = registry.current();
            assert_eq!(snapshot.len(), 1);
            let normal = snapshot.get(ModeKind::Normal);
            assert!(normal.is_some());
            if let Some(cfg) = normal {
                assert_eq!(cfg.system_prompt, "normal prompt");
            }
            assert!(snapshot.get(ModeKind::Anonymous).is_none());
        }
    }

    #[test]
    fn custom_mode_row_is_config_only() {
        let mut custom = config("doctor", "doctor mode prompt");
        custom.language_mix = LanguageMix::English;
        let built = ModeRegistry::new(vec![config("normal", "normal prompt"), custom]);
        assert!(built.is_ok());
        if let Ok(registry) = built {
            let snapshot = registry.current();
            assert_eq!(snapshot.len(), 2);
            let doctor = snapshot.get_by_name("doctor");
            assert!(doctor.is_some());
            if let Some(cfg) = doctor {
                assert_eq!(cfg.kind(), None);
                assert_eq!(cfg.language_mix, LanguageMix::English);
            }
        }
    }

    #[tokio::test]
    async fn reload_broadcasts_and_bad_reload_keeps_old_snapshot() {
        let built = ModeRegistry::new(vec![config("normal", "v1")]);
        assert!(built.is_ok());
        if let Ok(registry) = built {
            let mut rx = registry.subscribe();

            let mut v2 = config("normal", "v2");
            v2.rate = 1.2;
            let reloaded = registry.reload(vec![v2, config("anonymous", "anon v1")]);
            assert!(reloaded.is_ok());
            let changed = next_change(&mut rx).await;
            assert!(changed.is_some());
            if let Some(snapshot) = changed {
                assert_eq!(snapshot.len(), 2);
                assert_eq!(
                    snapshot
                        .get(ModeKind::Normal)
                        .map(|c| c.system_prompt.as_str()),
                    Some("v2")
                );
            }

            let mut bad = config("normal", "bad");
            bad.rate = 5.0;
            assert!(matches!(
                registry.reload(vec![bad]),
                Err(ModeError::InvalidRate)
            ));
            let current = registry.current();
            assert_eq!(current.len(), 2);
            assert_eq!(
                current
                    .get(ModeKind::Normal)
                    .map(|c| c.system_prompt.as_str()),
                Some("v2")
            );
        }
    }
    #[test]
    fn prompt_version_changes_only_when_prompt_text_changes() {
        let base = config("normal", "prompt v1");
        let version = base.prompt_version();
        assert_eq!(version, prompt_version("prompt v1", &base.context_card));
        assert_eq!(version.len(), 16);
        assert!(version.chars().all(|ch| ch.is_ascii_hexdigit()));
        // Same prompt text → same key (deterministic across instances).
        assert_eq!(config("normal", "prompt v1").prompt_version(), version);

        let mut prompt_changed = config("normal", "prompt v2");
        assert_ne!(prompt_changed.prompt_version(), version);

        let mut card_changed = config("normal", "prompt v1");
        card_changed.context_card = "Different card.".to_owned();
        assert_ne!(card_changed.prompt_version(), version);
        // Same system prompt but different context card is a different key,
        // so swapping the card back restores the original key.
        assert_eq!(
            prompt_version("prompt v1", &base.context_card),
            base.prompt_version()
        );

        // Non-prompt edits keep the version key stable.
        prompt_changed.voice = "english-formal".to_owned();
        prompt_changed.rate = 1.25;
        prompt_changed.language_mix = LanguageMix::English;
        prompt_changed.policy.take_message = false;
        assert_ne!(prompt_changed.prompt_version(), version);
        let mut same_prompt = config("normal", "prompt v1");
        same_prompt.voice = "english-formal".to_owned();
        same_prompt.rate = 1.25;
        same_prompt.language_mix = LanguageMix::English;
        same_prompt.policy.take_message = false;
        assert_eq!(same_prompt.prompt_version(), version);

        // Sentinel for a mode with no config row.
        assert_ne!(prompt_version("", ""), version);
    }

    #[test]
    fn tts_params_map_voice_rate_and_language_mix() {
        let mut cfg = config("normal", "prompt");
        cfg.voice = "shubh_enhi_ads".to_owned();
        cfg.rate = 1.15;
        cfg.language_mix = LanguageMix::Hinglish;
        let params = cfg.tts_params();
        assert_eq!(params.voice, "shubh_enhi_ads");
        assert_eq!(params.rate, 1.15);
        assert_eq!(params.language, ports::tts::Language::Hinglish);
        assert!(params.validate().is_ok());

        cfg.language_mix = LanguageMix::Hindi;
        assert_eq!(cfg.tts_params().language, ports::tts::Language::Hindi);
        cfg.language_mix = LanguageMix::English;
        assert_eq!(cfg.tts_params().language, ports::tts::Language::English);
    }
}
