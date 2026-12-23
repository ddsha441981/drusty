//! Task-based degradation ladder (T-020, ADR-011).
//!
//! Each task has an ordered tier list (best first). A tier maps to a route
//! `level` and carries a budget class; when the caller's budget flag disallows
//! paid tiers or the tier's provider is unhealthy, the ladder skips to the
//! next tier. Rungs (`RouteEntry`) come from the pool snapshot, which is
//! hot-reloaded by [`crate::pool::RouteStore`].

use ports::Task;

use crate::pool::{HealthFilter, RouteEntry};

/// Budget class of a ladder tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetClass {
    /// Free tier (local model / free quota): always allowed.
    Free,
    /// Paid tier: skipped when [`BudgetFlags::allow_paid`] is false.
    Paid,
}

/// Budget flags supplied by the caller (T-077 budget engine flips these).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetFlags {
    /// Whether paid tiers may be selected.
    pub allow_paid: bool,
}

impl Default for BudgetFlags {
    fn default() -> Self {
        Self { allow_paid: true }
    }
}

/// One ordered tier in a task's degradation ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tier {
    /// Route level (`routes.level`).
    pub level: i32,
    /// Budget class checked against [`BudgetFlags`].
    pub budget: BudgetClass,
}

/// Ordered tier list for one task (best first).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ladder {
    tiers: Vec<Tier>,
}

impl Ladder {
    /// Builds a ladder from tiers ordered best first.
    pub fn new(tiers: Vec<Tier>) -> Self {
        Self { tiers }
    }

    /// Configured tiers, best first.
    pub fn tiers(&self) -> &[Tier] {
        &self.tiers
    }

    /// True when the tier at route `level` may be used under `budget`
    /// (T-077 enforcement filters candidates with this).
    pub fn allows_level(&self, level: i32, budget: BudgetFlags) -> bool {
        self.tiers.iter().any(|tier| {
            tier.level == level && (tier.budget == BudgetClass::Free || budget.allow_paid)
        })
    }

    /// Picks the best tier in order that has a healthy, budget-allowed
    /// candidate; returns `None` when every tier is skipped.
    pub fn select<'a>(
        &self,
        candidates: &'a [RouteEntry],
        health: &dyn HealthFilter,
        budget: BudgetFlags,
    ) -> Option<&'a RouteEntry> {
        for tier in &self.tiers {
            if tier.budget == BudgetClass::Paid && !budget.allow_paid {
                continue;
            }
            if let Some(entry) = candidates
                .iter()
                .find(|entry| entry.level == tier.level && health.allows(entry.provider_id))
            {
                return Some(entry);
            }
        }
        None
    }
}

/// Per-task degradation ladder configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LadderConfig {
    brain: Ladder,
    classify: Ladder,
    summary: Ladder,
    embed: Ladder,
}

impl Default for LadderConfig {
    fn default() -> Self {
        let cloud_then_local = Ladder::new(vec![
            Tier {
                level: 1,
                budget: BudgetClass::Paid,
            },
            Tier {
                level: 2,
                budget: BudgetClass::Free,
            },
        ]);
        Self {
            brain: cloud_then_local.clone(),
            classify: cloud_then_local.clone(),
            summary: cloud_then_local,
            embed: Ladder::new(vec![Tier {
                level: 1,
                budget: BudgetClass::Free,
            }]),
        }
    }
}

impl LadderConfig {
    /// Returns the ladder configured for `task`.
    pub fn for_task(&self, task: Task) -> &Ladder {
        match task {
            Task::Brain => &self.brain,
            Task::Classify => &self.classify,
            Task::Summary => &self.summary,
            Task::Embed => &self.embed,
        }
    }

    /// Replaces the ladder configured for `task`.
    pub fn set(&mut self, task: Task, ladder: Ladder) {
        match task {
            Task::Brain => self.brain = ladder,
            Task::Classify => self.classify = ladder,
            Task::Summary => self.summary = ladder,
            Task::Embed => self.embed = ladder,
        }
    }

    /// Selects the best healthy, budget-allowed candidate for `task`.
    pub fn select<'a>(
        &self,
        task: Task,
        candidates: &'a [RouteEntry],
        health: &dyn HealthFilter,
        budget: BudgetFlags,
    ) -> Option<&'a RouteEntry> {
        self.for_task(task).select(candidates, health, budget)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::AllowAll;
    use uuid::Uuid;

    fn entry(level: i32, provider: u128) -> RouteEntry {
        RouteEntry {
            provider_id: Uuid::from_u128(provider),
            provider_name: format!("provider-{provider}"),
            base_url: "http://provider.test/v1".to_owned(),
            model: format!("model-level-{level}"),
            temperature: None,
            level,
            priority: 10,
            weight: 1,
        }
    }

    struct RejectProvider(Uuid);

    impl HealthFilter for RejectProvider {
        fn allows(&self, provider_id: Uuid) -> bool {
            provider_id != self.0
        }
    }

    #[test]
    fn ladder_skips_unhealthy_tier_and_picks_next() {
        let ladder = Ladder::new(vec![
            Tier {
                level: 1,
                budget: BudgetClass::Paid,
            },
            Tier {
                level: 2,
                budget: BudgetClass::Free,
            },
        ]);
        let candidates = vec![entry(1, 1), entry(2, 2)];
        let budget = BudgetFlags::default();
        let best = ladder.select(&candidates, &AllowAll, budget);
        assert_eq!(best.map(|e| e.level), Some(1));

        let unhealthy = RejectProvider(Uuid::from_u128(1));
        let next = ladder.select(&candidates, &unhealthy, budget);
        assert_eq!(next.map(|e| e.level), Some(2));

        let all_bad = RejectProvider(Uuid::from_u128(1));
        let only_tier_one = vec![entry(1, 1)];
        assert!(ladder.select(&only_tier_one, &all_bad, budget).is_none());
    }

    #[test]
    fn ladder_honors_budget_flag() {
        let config = LadderConfig::default();
        let candidates = vec![entry(1, 1), entry(2, 2)];

        let paid_ok = config.select(
            Task::Brain,
            &candidates,
            &AllowAll,
            BudgetFlags { allow_paid: true },
        );
        assert_eq!(paid_ok.map(|e| e.level), Some(1));

        let free_only = config.select(
            Task::Brain,
            &candidates,
            &AllowAll,
            BudgetFlags { allow_paid: false },
        );
        assert_eq!(free_only.map(|e| e.level), Some(2));

        let blocked = Ladder::new(vec![Tier {
            level: 1,
            budget: BudgetClass::Paid,
        }]);
        assert!(blocked
            .select(&candidates, &AllowAll, BudgetFlags { allow_paid: false })
            .is_none());

        let embed_candidates = [entry(1, 2)];
        let embed = config.select(
            Task::Embed,
            &embed_candidates,
            &AllowAll,
            BudgetFlags { allow_paid: false },
        );
        assert_eq!(embed.map(|e| e.level), Some(1));
    }

    #[test]
    fn ladder_config_is_per_task() {
        let mut config = LadderConfig::default();
        let custom = Ladder::new(vec![Tier {
            level: 7,
            budget: BudgetClass::Free,
        }]);
        config.set(Task::Classify, custom.clone());
        assert_eq!(config.for_task(Task::Classify), &custom);
        assert_ne!(config.for_task(Task::Brain), &custom);
        assert_eq!(config.for_task(Task::Embed).tiers().len(), 1);
        assert_eq!(config.for_task(Task::Brain).tiers().len(), 2);
    }
}
