//! Budget enforcement + auto-degrade (T-077; ADR-010, ADR-011).
//!
//! Reads the hot-reloaded [`Config`] from the T-065 store and the tenant's
//! metered spend from `usage_log` (T-021), then derives ladder
//! [`BudgetFlags`] and message-only state per scope (tenant-wide or one
//! task):
//!
//! * reaching `alert_threshold` of a cap raises a [`AlertKind::Threshold`]
//!   alert (once per scope/window/period);
//! * reaching 100% of a cap is a breach; the configured [`BreachAction`]
//!   decides the response: `degrade_ladder` flips `allow_paid` off so the
//!   ladder skips paid tiers, `message_only` enters message-only mode (no
//!   long generations), `alert_only` only raises the alert;
//! * a breach that persists on the next assessment of a `degrade_ladder`
//!   scope escalates to message-only mode;
//! * spend dropping below the caps again (next UTC day / month) clears the
//!   restriction back to [`Level::Normal`].
//!
//! `now` is always passed in explicitly so tests can drive a fake clock and
//! the UTC day/month windows are derived from it in SQL.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use ports::pii_vault::TenantId;
use sqlx::{PgPool, Row};
use tokio::sync::watch;
use uuid::Uuid;

use crate::budget::{BreachAction, Caps, Config};
use crate::degrade::BudgetFlags;

/// Maximum alert events retained per tenant in memory (bounded log, like the
/// breaker's event log).
pub const EVENT_LOG_CAPACITY: usize = 256;

/// Scope key used for tenant-wide caps.
const TENANT_SCOPE: &str = "tenant";

/// Typed enforcement errors; never carries PII.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Database failure while aggregating spend.
    #[error("budget enforcement database error")]
    Db(#[from] sqlx::Error),
}

/// Cap window an alert or breach belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Window {
    /// Daily cap (UTC day).
    Day,
    /// Monthly cap (UTC month).
    Month,
}

impl Window {
    /// Stable wire/log name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Month => "month",
        }
    }
}

/// What kind of budget alert fired.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AlertKind {
    /// Spend reached the configured alert threshold (for example 80%).
    Threshold,
    /// Spend reached 100% of the cap.
    Breach,
}

impl AlertKind {
    /// Stable wire/log name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Threshold => "threshold",
            Self::Breach => "breach",
        }
    }
}

/// One fired budget alert (threshold crossing or breach).
#[derive(Debug, Clone, PartialEq)]
pub struct AlertEvent {
    /// Scope the alert belongs to: `tenant` or a task slug.
    pub scope: String,
    /// Cap window the alert belongs to.
    pub window: Window,
    /// Alert kind.
    pub kind: AlertKind,
    /// Period label (`YYYY-MM-DD` for day caps, `YYYY-MM` for month caps).
    pub period: String,
    /// Spend at the time the alert fired (USD).
    pub spent_usd: f64,
    /// Cap the spend was compared against (USD).
    pub cap_usd: f64,
    /// `spent_usd / cap_usd`.
    pub ratio: f64,
}

/// Highest active enforcement level across all scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Level {
    /// Every scope is under its alert threshold.
    #[default]
    Normal,
    /// A cap is at or above the alert threshold.
    Alert,
    /// A cap is breached: paid ladder tiers are skipped.
    Degraded,
    /// Persistent breach: message-only mode (no long generations).
    MessageOnly,
}

impl Level {
    /// Stable wire/log name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Alert => "alert",
            Self::Degraded => "degraded",
            Self::MessageOnly => "message_only",
        }
    }
}

/// Enforcement flags for one scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeFlags {
    /// Whether paid ladder tiers may be selected.
    pub allow_paid: bool,
    /// Message-only mode: no long generations.
    pub message_only: bool,
}

impl Default for ScopeFlags {
    fn default() -> Self {
        Self {
            allow_paid: true,
            message_only: false,
        }
    }
}

/// Effective decision after one assessment; published on the tracker's watch
/// channel so callers and the health surface can observe level changes.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Decision {
    /// Highest active level across scopes.
    pub level: Level,
    /// Tenant-wide flags applying to every task.
    pub tenant: ScopeFlags,
    /// Per-task flags for tasks with a task-level restriction.
    pub tasks: BTreeMap<String, ScopeFlags>,
    /// Alerts fired by this assessment (empty when nothing newly crossed).
    pub alerts: Vec<AlertEvent>,
}

impl Decision {
    /// Effective flags for `task`: tenant-wide restriction OR task-level.
    pub fn flags_for(&self, task: &str) -> ScopeFlags {
        let task_flags = self.tasks.get(task).copied().unwrap_or_default();
        ScopeFlags {
            allow_paid: self.tenant.allow_paid && task_flags.allow_paid,
            message_only: self.tenant.message_only || task_flags.message_only,
        }
    }

    /// Ladder budget flags for `task` (for [`crate::degrade::LadderConfig`]).
    pub fn budget_flags(&self, task: &str) -> BudgetFlags {
        BudgetFlags {
            allow_paid: self.flags_for(task).allow_paid,
        }
    }
}

/// Spend totals for one task (or the tenant) in the current UTC day/month.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Totals {
    /// Spend since UTC midnight (USD).
    pub daily_usd: f64,
    /// Spend since the first of the UTC month (USD).
    pub monthly_usd: f64,
}

impl Totals {
    fn add(&mut self, other: &Self) {
        self.daily_usd += other.daily_usd;
        self.monthly_usd += other.monthly_usd;
    }
}

/// Spend snapshot loaded from `usage_log` for one assessment.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Spend {
    /// Current UTC day (`YYYY-MM-DD`).
    pub day: String,
    /// Current UTC month (`YYYY-MM`).
    pub month: String,
    /// Per-task totals.
    pub tasks: BTreeMap<String, Totals>,
}

impl Spend {
    /// Totals summed across all tasks.
    pub fn total(&self) -> Totals {
        let mut total = Totals::default();
        for totals in self.tasks.values() {
            total.add(totals);
        }
        total
    }

    /// Totals for one task (zero when unseen).
    pub fn task(&self, task: &str) -> Totals {
        self.tasks.get(task).copied().unwrap_or_default()
    }
}

/// Loads the tenant's spend for the UTC day/month containing `now`.
pub async fn load_spend(pool: &PgPool, tenant: TenantId, now: SystemTime) -> Result<Spend, Error> {
    let epoch = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let labels = sqlx::query(
        "SELECT to_char(date_trunc('day', to_timestamp($1) AT TIME ZONE 'UTC'), 'YYYY-MM-DD') AS day, \
                to_char(date_trunc('month', to_timestamp($1) AT TIME ZONE 'UTC'), 'YYYY-MM') AS month",
    )
    .bind(epoch)
    .fetch_one(pool)
    .await?;
    let day: String = labels.try_get("day")?;
    let month: String = labels.try_get("month")?;
    let rows = sqlx::query(
        "SELECT task, \
            COALESCE(SUM(cost_est) FILTER (WHERE ts >= date_trunc('day', to_timestamp($2) AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'), 0)::float8 AS daily_usd, \
            COALESCE(SUM(cost_est) FILTER (WHERE ts >= date_trunc('month', to_timestamp($2) AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'), 0)::float8 AS monthly_usd \
         FROM usage_log WHERE tenant_id = $1 GROUP BY task ORDER BY task",
    )
    .bind(tenant.as_uuid())
    .bind(epoch)
    .fetch_all(pool)
    .await?;
    let mut tasks = BTreeMap::new();
    for row in rows {
        let task: String = row.try_get("task")?;
        tasks.insert(
            task,
            Totals {
                daily_usd: row.try_get("daily_usd")?,
                monthly_usd: row.try_get("monthly_usd")?,
            },
        );
    }
    Ok(Spend { day, month, tasks })
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct AlertKey {
    scope: String,
    window: Window,
    kind: AlertKind,
    period: String,
}

#[derive(Debug, Default)]
struct TenantState {
    degraded: BTreeSet<String>,
    message_only: BTreeSet<String>,
    fired: BTreeSet<AlertKey>,
    events: VecDeque<AlertEvent>,
    decision: Decision,
}

/// Pure assessment: applies `config` and `spend` to `state`, mutating the
/// degraded/message-only/fired sets and returning the new decision.
fn assess_state(state: &mut TenantState, config: &Config, spend: &Spend) -> Decision {
    let mut scopes: Vec<(String, Totals, Caps)> = Vec::new();
    if !config.tenant_caps.is_empty() {
        scopes.push((TENANT_SCOPE.to_owned(), spend.total(), config.tenant_caps));
    }
    for (task, caps) in &config.task_caps {
        if !caps.is_empty() {
            scopes.push((task.clone(), spend.task(task), *caps));
        }
    }

    let mut fired: Vec<AlertEvent> = Vec::new();
    let mut breached: BTreeSet<String> = BTreeSet::new();
    let mut alert_active = false;
    for (scope, totals, caps) in &scopes {
        let windows = [
            (
                Window::Day,
                caps.daily_usd,
                totals.daily_usd,
                spend.day.as_str(),
            ),
            (
                Window::Month,
                caps.monthly_usd,
                totals.monthly_usd,
                spend.month.as_str(),
            ),
        ];
        for (window, cap, spent, period) in windows {
            let Some(cap) = cap else { continue };
            if !(cap.is_finite() && cap > 0.0) {
                continue;
            }
            let ratio = spent / cap;
            if ratio >= config.alert_threshold {
                alert_active = true;
                fire_alert(
                    state,
                    &mut fired,
                    AlertEvent {
                        scope: scope.clone(),
                        window,
                        kind: AlertKind::Threshold,
                        period: period.to_owned(),
                        spent_usd: spent,
                        cap_usd: cap,
                        ratio,
                    },
                );
            }
            if ratio >= 1.0 {
                breached.insert(scope.clone());
                fire_alert(
                    state,
                    &mut fired,
                    AlertEvent {
                        scope: scope.clone(),
                        window,
                        kind: AlertKind::Breach,
                        period: period.to_owned(),
                        spent_usd: spent,
                        cap_usd: cap,
                        ratio,
                    },
                );
            }
        }
    }
    // Drop fired keys from rolled-over periods so new days/months alert again.
    state.fired.retain(|key| match key.window {
        Window::Day => key.period == spend.day,
        Window::Month => key.period == spend.month,
    });

    let mut next_degraded = BTreeSet::new();
    let mut next_message_only = BTreeSet::new();
    for scope in &breached {
        match config.breach_action {
            BreachAction::AlertOnly => {}
            BreachAction::MessageOnly => {
                next_message_only.insert(scope.clone());
            }
            BreachAction::DegradeLadder => {
                if state.degraded.contains(scope) || state.message_only.contains(scope) {
                    next_message_only.insert(scope.clone());
                } else {
                    next_degraded.insert(scope.clone());
                }
            }
        }
    }
    state.degraded = next_degraded;
    state.message_only = next_message_only;

    let tenant = scope_flags(state, TENANT_SCOPE);
    let mut tasks = BTreeMap::new();
    for scope in state.degraded.iter().chain(state.message_only.iter()) {
        if scope != TENANT_SCOPE {
            tasks.insert(scope.clone(), scope_flags(state, scope));
        }
    }
    let level = if !state.message_only.is_empty() {
        Level::MessageOnly
    } else if !state.degraded.is_empty() {
        Level::Degraded
    } else if alert_active {
        Level::Alert
    } else {
        Level::Normal
    };

    for alert in &fired {
        if state.events.len() >= EVENT_LOG_CAPACITY {
            state.events.pop_front();
        }
        state.events.push_back(alert.clone());
    }

    Decision {
        level,
        tenant,
        tasks,
        alerts: fired,
    }
}

fn scope_flags(state: &TenantState, scope: &str) -> ScopeFlags {
    let restricted = state.degraded.contains(scope) || state.message_only.contains(scope);
    ScopeFlags {
        allow_paid: !restricted,
        message_only: state.message_only.contains(scope),
    }
}

fn fire_alert(state: &mut TenantState, fired: &mut Vec<AlertEvent>, event: AlertEvent) {
    let key = AlertKey {
        scope: event.scope.clone(),
        window: event.window,
        kind: event.kind,
        period: event.period.clone(),
    };
    if state.fired.insert(key) {
        fired.push(event);
    }
}

/// Budget tracker: loads spend from `usage_log`, evaluates the T-065 config
/// and publishes the latest [`Decision`] on a watch channel.
pub struct Tracker {
    pool: PgPool,
    inner: Mutex<BTreeMap<Uuid, TenantState>>,
    decision: watch::Sender<Arc<Decision>>,
}

impl Tracker {
    /// Creates a tracker over the pool with a normal (no restriction) state.
    pub fn new(pool: PgPool) -> Self {
        let (decision, _rx) = watch::channel(Arc::new(Decision::default()));
        Self {
            pool,
            inner: Mutex::new(BTreeMap::new()),
            decision,
        }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<Uuid, TenantState>> {
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Runs one assessment for `tenant` against `config` at `now`: loads
    /// fresh spend, applies threshold/breach transitions, logs alerts and
    /// publishes the new decision.
    pub async fn check(
        &self,
        tenant: TenantId,
        config: &Config,
        now: SystemTime,
    ) -> Result<Arc<Decision>, Error> {
        let spend = load_spend(&self.pool, tenant, now).await?;
        Ok(self.assess(tenant, config, &spend))
    }

    /// Applies config + spend to the in-memory state (no DB query) and
    /// publishes the resulting decision.
    pub fn assess(&self, tenant: TenantId, config: &Config, spend: &Spend) -> Arc<Decision> {
        let mut guard = self.lock();
        let state = guard.entry(tenant.as_uuid()).or_default();
        let decision = Arc::new(assess_state(state, config, spend));
        let previous_level = state.decision.level;
        state.decision = (*decision).clone();
        drop(guard);
        for alert in &decision.alerts {
            match alert.kind {
                AlertKind::Threshold => tracing::info!(
                    event = "budget_alert_threshold",
                    scope = %alert.scope,
                    window = alert.window.as_str(),
                    period = %alert.period,
                    ratio = alert.ratio,
                    spent_usd = alert.spent_usd,
                    cap_usd = alert.cap_usd,
                    "budget alert threshold reached"
                ),
                AlertKind::Breach => tracing::warn!(
                    event = "budget_breach",
                    scope = %alert.scope,
                    window = alert.window.as_str(),
                    period = %alert.period,
                    ratio = alert.ratio,
                    spent_usd = alert.spent_usd,
                    cap_usd = alert.cap_usd,
                    "budget cap breached"
                ),
            }
        }
        if decision.level != previous_level {
            tracing::info!(
                event = "budget_level_changed",
                from = previous_level.as_str(),
                to = decision.level.as_str(),
                "budget enforcement level changed"
            );
        }
        let _ = self.decision.send_replace(decision.clone());
        decision
    }

    /// Latest published decision (v1 single-tenant snapshot).
    pub fn current(&self) -> Arc<Decision> {
        self.decision.borrow().clone()
    }

    /// Subscribes to decision updates.
    pub fn subscribe(&self) -> watch::Receiver<Arc<Decision>> {
        self.decision.subscribe()
    }

    /// Bounded alert event log for `tenant` (oldest first).
    pub fn events(&self, tenant: TenantId) -> Vec<AlertEvent> {
        let guard = self.lock();
        guard
            .get(&tenant.as_uuid())
            .map(|state| state.events.iter().cloned().collect())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spend(day: &str, month: &str, tasks: &[(&str, f64, f64)]) -> Spend {
        let mut map = BTreeMap::new();
        for (task, daily, monthly) in tasks {
            map.insert(
                (*task).to_owned(),
                Totals {
                    daily_usd: *daily,
                    monthly_usd: *monthly,
                },
            );
        }
        Spend {
            day: day.to_owned(),
            month: month.to_owned(),
            tasks: map,
        }
    }

    fn caps(daily: Option<f64>, monthly: Option<f64>) -> Caps {
        Caps {
            daily_usd: daily,
            monthly_usd: monthly,
        }
    }

    fn tracker() -> Result<Tracker, Box<dyn std::error::Error>> {
        // `assess` never touches the pool; a lazy pool avoids any connection.
        let pool = PgPool::connect_lazy("postgres://enforce:unused@127.0.0.1:1/enforce")?;
        Ok(Tracker::new(pool))
    }

    #[tokio::test]
    async fn threshold_alert_fires_once_at_eighty_percent() -> Result<(), Box<dyn std::error::Error>>
    {
        let tracker = tracker()?;
        let tenant = TenantId::new(Uuid::from_u128(1));
        let config = Config {
            alert_threshold: 0.8,
            breach_action: BreachAction::DegradeLadder,
            tenant_caps: caps(Some(10.0), None),
            ..Config::default()
        };
        let at_80 = spend("2026-12-24", "2026-12", &[("brain", 8.0, 8.0)]);
        let first = tracker.assess(tenant, &config, &at_80);
        assert_eq!(first.level, Level::Alert);
        assert_eq!(first.alerts.len(), 1);
        let alert = &first.alerts[0];
        assert_eq!(alert.scope, "tenant");
        assert_eq!(alert.window, Window::Day);
        assert_eq!(alert.kind, AlertKind::Threshold);
        assert_eq!(alert.period, "2026-12-24");
        assert!((alert.spent_usd - 8.0).abs() < 1e-9);
        assert!((alert.cap_usd - 10.0).abs() < 1e-9);
        assert!((alert.ratio - 0.8).abs() < 1e-9);
        assert!(first.tenant.allow_paid);
        assert!(!first.tenant.message_only);

        // Re-assessing the same spend does not duplicate the alert.
        let repeat = tracker.assess(tenant, &config, &at_80);
        assert_eq!(repeat.level, Level::Alert);
        assert!(repeat.alerts.is_empty());
        assert_eq!(tracker.events(tenant).len(), 1);
        assert_eq!(tracker.current().level, Level::Alert);

        let breach = tracker.assess(
            tenant,
            &config,
            &spend("2026-12-24", "2026-12", &[("brain", 10.5, 10.5)]),
        );
        assert_eq!(breach.alerts.len(), 1);
        assert_eq!(breach.alerts[0].kind, AlertKind::Breach);
        assert_eq!(breach.level, Level::Degraded);
        assert!(!breach.tenant.allow_paid);
        assert!(!breach.budget_flags("brain").allow_paid);
        Ok(())
    }

    #[tokio::test]
    async fn persistent_breach_escalates_to_message_only() -> Result<(), Box<dyn std::error::Error>>
    {
        let tracker = tracker()?;
        let tenant = TenantId::new(Uuid::from_u128(1));
        let config = Config {
            alert_threshold: 0.8,
            breach_action: BreachAction::DegradeLadder,
            tenant_caps: caps(Some(10.0), None),
            ..Config::default()
        };
        let over = spend("2026-12-24", "2026-12", &[("brain", 11.0, 11.0)]);

        let degraded = tracker.assess(tenant, &config, &over);
        assert_eq!(degraded.level, Level::Degraded);
        assert!(!degraded.tenant.allow_paid);
        assert!(!degraded.tenant.message_only);
        assert_eq!(degraded.alerts.len(), 2);
        assert_eq!(degraded.alerts[0].kind, AlertKind::Threshold);
        assert_eq!(degraded.alerts[1].kind, AlertKind::Breach);

        let escalated = tracker.assess(tenant, &config, &over);
        assert_eq!(escalated.level, Level::MessageOnly);
        assert!(!escalated.tenant.allow_paid);
        assert!(escalated.tenant.message_only);
        assert!(escalated.flags_for("summary").message_only);
        assert!(escalated.alerts.is_empty());
        assert_eq!(tracker.events(tenant).len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn breach_action_rules_drive_the_response() -> Result<(), Box<dyn std::error::Error>> {
        let tracker = tracker()?;
        let config_for = |action: BreachAction| Config {
            alert_threshold: 0.8,
            breach_action: action,
            tenant_caps: caps(Some(10.0), None),
            ..Config::default()
        };
        let over = spend("2026-12-24", "2026-12", &[("brain", 12.0, 12.0)]);

        let message_only_tenant = TenantId::new(Uuid::from_u128(1));
        let direct = tracker.assess(
            message_only_tenant,
            &config_for(BreachAction::MessageOnly),
            &over,
        );
        assert_eq!(direct.level, Level::MessageOnly);
        assert!(direct.tenant.message_only);
        assert!(!direct.tenant.allow_paid);
        assert!(direct.alerts.iter().any(|a| a.kind == AlertKind::Breach));

        let alert_only_tenant = TenantId::new(Uuid::from_u128(2));
        let keep_spending = tracker.assess(
            alert_only_tenant,
            &config_for(BreachAction::AlertOnly),
            &over,
        );
        assert_eq!(keep_spending.level, Level::Alert);
        assert!(keep_spending.tenant.allow_paid);
        assert!(!keep_spending.tenant.message_only);
        assert!(keep_spending
            .alerts
            .iter()
            .any(|a| a.kind == AlertKind::Breach));
        Ok(())
    }

    #[tokio::test]
    async fn task_cap_restricts_only_that_task_and_tenant_cap_restricts_all(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let tracker = tracker()?;
        let base = Config {
            alert_threshold: 0.8,
            breach_action: BreachAction::DegradeLadder,
            ..Config::default()
        };
        let mut task_caps = BTreeMap::new();
        task_caps.insert("brain".to_owned(), caps(Some(2.0), None));
        let config = Config {
            task_caps,
            ..base.clone()
        };
        let task_tenant = TenantId::new(Uuid::from_u128(1));
        let decision = tracker.assess(
            task_tenant,
            &config,
            &spend(
                "2026-12-24",
                "2026-12",
                &[("brain", 2.5, 2.5), ("summary", 0.0, 0.0)],
            ),
        );
        assert_eq!(decision.level, Level::Degraded);
        assert!(decision.tenant.allow_paid);
        assert!(!decision.flags_for("brain").allow_paid);
        assert!(decision.flags_for("summary").allow_paid);
        assert!(decision.flags_for("classify").allow_paid);
        assert!(decision.tasks.contains_key("brain"));
        assert!(!decision.tasks.contains_key("summary"));

        let tenant_wide = Config {
            tenant_caps: caps(Some(5.0), None),
            ..base
        };
        let wide_tenant = TenantId::new(Uuid::from_u128(2));
        let wide = tracker.assess(
            wide_tenant,
            &tenant_wide,
            &spend(
                "2026-12-24",
                "2026-12",
                &[("brain", 2.5, 2.5), ("summary", 3.0, 3.0)],
            ),
        );
        assert_eq!(wide.level, Level::Degraded);
        assert!(!wide.tenant.allow_paid);
        assert!(!wide.flags_for("classify").allow_paid);
        assert!(!wide.budget_flags("embed").allow_paid);
        Ok(())
    }

    #[tokio::test]
    async fn spend_reset_next_day_restores_normal_and_realerts(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let tracker = tracker()?;
        let tenant = TenantId::new(Uuid::from_u128(1));
        let config = Config {
            alert_threshold: 0.8,
            breach_action: BreachAction::DegradeLadder,
            tenant_caps: caps(Some(10.0), None),
            ..Config::default()
        };
        let day_one = spend("2026-12-24", "2026-12", &[("brain", 11.0, 11.0)]);
        let _ = tracker.assess(tenant, &config, &day_one);
        let escalated = tracker.assess(tenant, &config, &day_one);
        assert_eq!(escalated.level, Level::MessageOnly);

        // Fake clock rolls past UTC midnight: the usage row is now yesterday.
        let day_two = spend("2026-12-25", "2026-12", &[("brain", 0.0, 11.0)]);
        let recovered = tracker.assess(tenant, &config, &day_two);
        assert_eq!(recovered.level, Level::Normal);
        assert!(recovered.tenant.allow_paid);
        assert!(!recovered.tenant.message_only);
        assert!(recovered.alerts.is_empty());
        assert_eq!(tracker.current().level, Level::Normal);

        // The 80% threshold alerts again in the new day period.
        let next_day_80 = spend("2026-12-25", "2026-12", &[("brain", 8.5, 11.5)]);
        let re_alert = tracker.assess(tenant, &config, &next_day_80);
        assert_eq!(re_alert.level, Level::Alert);
        assert_eq!(re_alert.alerts.len(), 1);
        assert_eq!(re_alert.alerts[0].kind, AlertKind::Threshold);
        assert_eq!(re_alert.alerts[0].period, "2026-12-25");
        Ok(())
    }

    #[tokio::test]
    async fn monthly_cap_breaches_while_daily_stays_under() -> Result<(), Box<dyn std::error::Error>>
    {
        let tracker = tracker()?;
        let tenant = TenantId::new(Uuid::from_u128(1));
        let config = Config {
            alert_threshold: 0.8,
            breach_action: BreachAction::DegradeLadder,
            tenant_caps: caps(Some(100.0), Some(20.0)),
            ..Config::default()
        };
        let decision = tracker.assess(
            tenant,
            &config,
            &spend("2026-12-24", "2026-12", &[("brain", 3.0, 21.0)]),
        );
        assert_eq!(decision.level, Level::Degraded);
        assert!(!decision.tenant.allow_paid);
        let breach = decision
            .alerts
            .iter()
            .find(|a| a.kind == AlertKind::Breach && a.window == Window::Month);
        assert!(breach.is_some());
        if let Some(breach) = breach {
            assert_eq!(breach.period, "2026-12");
            assert!((breach.ratio - 1.05).abs() < 1e-9);
        }
        Ok(())
    }
}
