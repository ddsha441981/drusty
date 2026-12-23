//! Budget configuration (T-065): tenant spend caps (tenant-wide + per task),
//! alert threshold and auto-degrade rule. Persisted in `budget_config` and
//! hot-reloaded through a watch channel; the T-077 enforcement engine reads
//! [`Store::current`] or subscribes to reloads.

use std::collections::BTreeMap;
use std::sync::Arc;

use ports::pii_vault::TenantId;
use serde_json::{json, Map, Value};
use sqlx::{PgPool, Row};
use tokio::sync::watch;

/// Default alert threshold (80% of a cap).
pub const DEFAULT_ALERT_THRESHOLD: f64 = 0.8;

/// Metered task slugs that may carry per-task caps (`ports::Task` names).
pub const CAP_TASKS: [&str; 4] = ["brain", "classify", "summary", "embed"];

/// Rule applied when a cap reaches 100% (T-077).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreachAction {
    /// Skip paid ladder tiers and keep serving on free/local tiers.
    DegradeLadder,
    /// Enter message-only mode (no long generations).
    MessageOnly,
    /// Emit the alert only and keep spending.
    AlertOnly,
}

impl BreachAction {
    /// Stable wire/storage name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DegradeLadder => "degrade_ladder",
            Self::MessageOnly => "message_only",
            Self::AlertOnly => "alert_only",
        }
    }

    /// Parses a wire/storage name; `None` for unknown values.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "degrade_ladder" => Some(Self::DegradeLadder),
            "message_only" => Some(Self::MessageOnly),
            "alert_only" => Some(Self::AlertOnly),
            _ => None,
        }
    }
}

/// Typed budget config errors.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Alert threshold must be strictly between 0 and 1.
    #[error("alert threshold must be between 0 and 1 (exclusive)")]
    InvalidThreshold,
    /// Breach action is not a supported rule.
    #[error("breach action must be degrade_ladder, message_only or alert_only")]
    InvalidAction,
    /// A cap value must be a finite positive USD amount.
    #[error("cap for {0} must be a positive amount")]
    InvalidCap(String),
    /// Cap task slug is not a known metered task.
    #[error("unknown cap task: {0}")]
    UnknownTask(String),
    /// Stored JSON did not match the budget config shape.
    #[error("stored budget config is invalid")]
    Stored,
    /// Database operation failed.
    #[error("database error")]
    Db(#[from] sqlx::Error),
}

/// Optional daily and monthly USD caps; `None` means uncapped.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Caps {
    /// Daily cap in USD.
    pub daily_usd: Option<f64>,
    /// Monthly cap in USD.
    pub monthly_usd: Option<f64>,
}

impl Caps {
    /// True when neither cap is set.
    pub fn is_empty(&self) -> bool {
        self.daily_usd.is_none() && self.monthly_usd.is_none()
    }

    fn validate(&self, scope: &str) -> Result<(), Error> {
        for value in [self.daily_usd, self.monthly_usd].into_iter().flatten() {
            if !(value.is_finite() && value > 0.0) {
                return Err(Error::InvalidCap(scope.to_owned()));
            }
        }
        Ok(())
    }

    fn as_json(&self) -> Value {
        json!({ "daily_usd": self.daily_usd, "monthly_usd": self.monthly_usd })
    }

    fn from_json(value: &Value) -> Result<Self, Error> {
        let obj = value.as_object().ok_or(Error::Stored)?;
        Ok(Self {
            daily_usd: opt_amount(obj.get("daily_usd"))?,
            monthly_usd: opt_amount(obj.get("monthly_usd"))?,
        })
    }
}

fn opt_amount(value: Option<&Value>) -> Result<Option<f64>, Error> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(num)) => num.as_f64().map(Some).ok_or(Error::Stored),
        Some(_) => Err(Error::Stored),
    }
}

/// Full tenant budget configuration snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// Fraction of a cap that triggers the alert (`0 < t < 1`).
    pub alert_threshold: f64,
    /// Rule applied when a cap reaches 100%.
    pub breach_action: BreachAction,
    /// Tenant-wide caps across all tasks.
    pub tenant_caps: Caps,
    /// Per-task caps keyed by [`CAP_TASKS`] slug.
    pub task_caps: BTreeMap<String, Caps>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            alert_threshold: DEFAULT_ALERT_THRESHOLD,
            breach_action: BreachAction::DegradeLadder,
            tenant_caps: Caps::default(),
            task_caps: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Validates the threshold, every cap amount and every task slug.
    pub fn validate(&self) -> Result<(), Error> {
        let threshold_ok = self.alert_threshold.is_finite()
            && self.alert_threshold > 0.0
            && self.alert_threshold < 1.0;
        if !threshold_ok {
            return Err(Error::InvalidThreshold);
        }
        self.tenant_caps.validate("tenant")?;
        for (task, caps) in &self.task_caps {
            if !CAP_TASKS.contains(&task.as_str()) {
                return Err(Error::UnknownTask(task.clone()));
            }
            caps.validate(task)?;
        }
        Ok(())
    }

    fn caps_to_json(&self) -> Value {
        let mut tasks = Map::new();
        for (task, caps) in &self.task_caps {
            tasks.insert(task.clone(), caps.as_json());
        }
        json!({ "tenant": self.tenant_caps.as_json(), "tasks": Value::Object(tasks) })
    }

    fn from_parts(
        alert_threshold: f64,
        breach_action: BreachAction,
        caps: &Value,
    ) -> Result<Self, Error> {
        let obj = caps.as_object().ok_or(Error::Stored)?;
        let tenant_caps = match obj.get("tenant") {
            Some(value) => Caps::from_json(value)?,
            None => Caps::default(),
        };
        let mut task_caps = BTreeMap::new();
        match obj.get("tasks") {
            None | Some(Value::Null) => {}
            Some(Value::Object(map)) => {
                for (task, value) in map {
                    task_caps.insert(task.clone(), Caps::from_json(value)?);
                }
            }
            Some(_) => return Err(Error::Stored),
        }
        let config = Self {
            alert_threshold,
            breach_action,
            tenant_caps,
            task_caps,
        };
        config.validate()?;
        Ok(config)
    }
}

/// Loads the tenant's budget config; a missing row yields the defaults.
pub async fn load(pool: &PgPool, tenant: TenantId) -> Result<Config, Error> {
    let row = sqlx::query(
        "SELECT alert_threshold::text AS alert_threshold, breach_action, caps::text AS caps \
         FROM budget_config WHERE tenant_id = $1",
    )
    .bind(tenant.as_uuid())
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(Config::default());
    };
    let threshold_text: String = row.try_get("alert_threshold")?;
    let alert_threshold: f64 = threshold_text.parse().map_err(|_| Error::Stored)?;
    let action_text: String = row.try_get("breach_action")?;
    let breach_action = BreachAction::parse(&action_text).ok_or(Error::Stored)?;
    let caps_text: String = row.try_get("caps")?;
    let caps: Value = serde_json::from_str(&caps_text).map_err(|_| Error::Stored)?;
    Config::from_parts(alert_threshold, breach_action, &caps)
}

/// Persists (upserts) the tenant's budget config after validation.
pub async fn save(pool: &PgPool, tenant: TenantId, config: &Config) -> Result<(), Error> {
    config.validate()?;
    let caps = config.caps_to_json().to_string();
    sqlx::query(
        "INSERT INTO budget_config (tenant_id, alert_threshold, breach_action, caps, updated_at) \
         VALUES ($1, $2, $3, $4::jsonb, now()) \
         ON CONFLICT (tenant_id) DO UPDATE SET \
            alert_threshold = EXCLUDED.alert_threshold, \
            breach_action = EXCLUDED.breach_action, \
            caps = EXCLUDED.caps, \
            updated_at = now()",
    )
    .bind(tenant.as_uuid())
    .bind(config.alert_threshold)
    .bind(config.breach_action.as_str())
    .bind(caps)
    .execute(pool)
    .await?;
    Ok(())
}

/// Hot-reloaded budget configuration store (watch channel, like
/// `policy::ModeRegistry`).
pub struct Store {
    tx: watch::Sender<Arc<Config>>,
}

impl Store {
    /// Builds a store from a validated config.
    pub fn new(config: Config) -> Result<Self, Error> {
        config.validate()?;
        let (tx, _rx) = watch::channel(Arc::new(config));
        Ok(Self { tx })
    }

    /// Loads the tenant config from `budget_config` (defaults when absent).
    pub async fn from_db(pool: &PgPool, tenant: TenantId) -> Result<Self, Error> {
        Self::new(load(pool, tenant).await?)
    }

    /// Current immutable snapshot (T-077 reads this per completion).
    pub fn current(&self) -> Arc<Config> {
        self.tx.borrow().clone()
    }

    /// Subscribes to reload notifications.
    pub fn subscribe(&self) -> watch::Receiver<Arc<Config>> {
        self.tx.subscribe()
    }

    /// Validates and swaps in a new snapshot; on error the old snapshot stays.
    pub fn reload(&self, config: Config) -> Result<Arc<Config>, Error> {
        config.validate()?;
        let snapshot = Arc::new(config);
        tracing::info!(event = "budget_config_reloaded", "budget config reloaded");
        let _ = self.tx.send_replace(snapshot.clone());
        Ok(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(daily: Option<f64>, monthly: Option<f64>) -> Caps {
        Caps {
            daily_usd: daily,
            monthly_usd: monthly,
        }
    }

    #[test]
    fn validate_accepts_defaults_and_rejects_bad_thresholds() {
        assert!(Config::default().validate().is_ok());
        for bad in [0.0, 1.0, 1.5, -0.2, f64::NAN, f64::INFINITY] {
            let config = Config {
                alert_threshold: bad,
                ..Config::default()
            };
            assert!(matches!(config.validate(), Err(Error::InvalidThreshold)));
        }
        let ok = Config {
            alert_threshold: 0.5,
            ..Config::default()
        };
        assert!(ok.validate().is_ok());
    }

    #[test]
    fn validate_rejects_zero_negative_and_unknown_caps() {
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let config = Config {
                tenant_caps: caps(Some(bad), None),
                ..Config::default()
            };
            assert!(matches!(config.validate(), Err(Error::InvalidCap(s)) if s == "tenant"));
            let mut task_caps = BTreeMap::new();
            task_caps.insert("brain".to_owned(), caps(None, Some(bad)));
            let config = Config {
                task_caps,
                ..Config::default()
            };
            assert!(matches!(config.validate(), Err(Error::InvalidCap(s)) if s == "brain"));
        }
        let mut task_caps = BTreeMap::new();
        task_caps.insert("voice".to_owned(), caps(Some(1.0), None));
        let config = Config {
            task_caps,
            ..Config::default()
        };
        assert!(matches!(config.validate(), Err(Error::UnknownTask(s)) if s == "voice"));
    }

    #[test]
    fn caps_json_round_trips_and_clears() {
        let mut task_caps = BTreeMap::new();
        task_caps.insert("brain".to_owned(), caps(Some(2.0), None));
        let config = Config {
            alert_threshold: 0.75,
            breach_action: BreachAction::MessageOnly,
            tenant_caps: caps(Some(5.0), Some(40.0)),
            task_caps,
        };
        let json = config.caps_to_json();
        let parsed = Config::from_parts(0.75, BreachAction::MessageOnly, &json);
        assert!(parsed.is_ok());
        if let Ok(parsed) = parsed {
            assert_eq!(parsed, config);
            assert!(parsed.validate().is_ok());
        }
        assert!(caps(None, None).is_empty());
        assert!(!caps(Some(1.0), None).is_empty());
        assert!(matches!(
            Config::from_parts(0.5, BreachAction::AlertOnly, &json!({ "tasks": 7 })),
            Err(Error::Stored)
        ));
    }

    #[test]
    fn breach_action_wire_names_round_trip() {
        for action in [
            BreachAction::DegradeLadder,
            BreachAction::MessageOnly,
            BreachAction::AlertOnly,
        ] {
            assert_eq!(BreachAction::parse(action.as_str()), Some(action));
        }
        assert_eq!(BreachAction::parse("nope"), None);
    }
}
