//! In-memory vault for tests and the per-call re-id map (ADR-015 §4:
//! "re-id map in-memory for call lifetime"). No encryption: data lives only in
//! process memory and disappears when the vault drops.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use ports::pii_vault::{CallerAlias, Error, Label, PiiVault, TenantId};

use crate::scrub::Scrubber;
use crate::RawNumber;

#[derive(Default)]
struct TenantState {
    raw_to_alias: HashMap<String, String>,
    alias_to_raw: HashMap<String, String>,
    next: u64,
}

#[derive(Default)]
struct State {
    tenants: HashMap<TenantId, TenantState>,
}

/// Process-local [`PiiVault`] implementation for tests and per-call maps.
pub struct MemoryVault {
    inner: Mutex<State>,
    scrubber: Scrubber,
}

impl Default for MemoryVault {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryVault {
    /// Creates an empty in-memory vault.
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(State::default()),
            scrubber: Scrubber::new(),
        }
    }

    /// Creates an in-memory vault whose scrubber masks the owner's number too.
    pub fn with_owner(owner: Option<&str>) -> Self {
        Self {
            inner: Mutex::new(State::default()),
            scrubber: Scrubber::new().with_owner(owner),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Recover poisoned state instead of panicking: the map holds only
        // strings and counters, so a poisoned guard carries no corruption.
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

#[async_trait]
impl PiiVault for MemoryVault {
    async fn tokenize(
        &self,
        tenant: TenantId,
        raw: &str,
        _label: Option<Label>,
    ) -> Result<CallerAlias, Error> {
        let raw = RawNumber::parse(raw)?;
        let mut state = self.lock();
        let tenant_state = state.tenants.entry(tenant).or_default();
        if let Some(existing) = tenant_state.raw_to_alias.get(raw.as_str()) {
            return Ok(CallerAlias::new(existing.clone()));
        }
        tenant_state.next += 1;
        let alias = format!("CALLER-{}", tenant_state.next);
        tenant_state
            .raw_to_alias
            .insert(raw.as_str().to_owned(), alias.clone());
        tenant_state
            .alias_to_raw
            .insert(alias.clone(), raw.as_str().to_owned());
        Ok(CallerAlias::new(alias))
    }

    async fn resolve(&self, tenant: TenantId, alias: &CallerAlias) -> Result<String, Error> {
        let state = self.lock();
        let raw = state
            .tenants
            .get(&tenant)
            .and_then(|tenant_state| tenant_state.alias_to_raw.get(alias.as_str()))
            .ok_or(Error::UnknownAlias)?;
        Ok(raw.clone())
    }

    async fn scrub_text(&self, _tenant: TenantId, text: &str) -> Result<String, Error> {
        Ok(self.scrubber.scrub(text))
    }
}
