//! Companion-app contact label sync (T-072; ADR-015, AGENTS.md §5).
//!
//! The app uploads labeled contacts only. A contact's first sync carries the
//! raw `number` (the minimal vault mapping upload): it is tokenized straight
//! into the PII vault (`pii_map`, AES-GCM encrypted) and only the minted
//! `CALLER-n` alias is stored in `contact_labels`. Later syncs send the
//! alias + label + pinned mode + blacklist intent (labels + aliases only).
//! Raw numbers are never stored in `contact_labels` and never logged.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use memory::{ContactLabel, LabelLookup, LabelStore};
use ports::pii_vault::{Error as VaultError, TenantId};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::AppState;

/// Maximum entries accepted by one `POST /contacts/sync` request.
pub const MAX_SYNC_CONTACTS: usize = 100;

/// Route body limit for `POST /contacts/sync` (100 labeled contacts).
pub const SYNC_MAX_BYTES: usize = 64 * 1024;

/// Pinned mode forced for spam-marked (blocked) contacts without an explicit pin.
pub const SPAM_MODE: &str = "spam";

/// One labeled contact uploaded by the companion app.
#[derive(Debug, Deserialize)]
pub struct SyncEntry {
    /// Existing vault alias (`CALLER-n`) for an already-mapped contact.
    pub alias: Option<String>,
    /// Raw phone number; only sent on a contact's first sync (minted into the vault).
    pub number: Option<String>,
    /// Human label ("Family", "Friend", "HR", …).
    pub label: String,
    /// Optional pinned mode config slug.
    pub pinned_mode: Option<String>,
    /// Blacklist intent (spam mark).
    #[serde(default)]
    pub blocked: bool,
}

/// Request body for `POST /contacts/sync`.
#[derive(Debug, Deserialize)]
pub struct SyncRequest {
    /// Labeled contacts to upsert; unlabeled contacts never appear here.
    pub contacts: Vec<SyncEntry>,
}

/// Response body for `POST /contacts/sync`.
#[derive(Debug, Serialize)]
pub struct SyncResponse {
    /// Number of label rows applied.
    pub synced: usize,
    /// Stored rows in request order (aliases only, never raw numbers).
    pub contacts: Vec<ContactLabel>,
}

/// Response body for `GET /contacts`.
#[derive(Debug, Serialize)]
pub struct ListResponse {
    /// Stored rows in alias order.
    pub contacts: Vec<ContactLabel>,
}

/// Response body for `GET /contacts/{alias}`.
#[derive(Debug, Serialize)]
pub struct LookupResponse {
    /// Deterministic label + effective mode lookup for the alias.
    pub contact: LabelLookup,
}

fn error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// Validated sync entry: either a complete alias-keyed label or a label that
/// still needs its raw number tokenized into the vault.
enum Prepared {
    Known(ContactLabel),
    Fresh(ContactLabel, String),
}

fn effective_pinned(entry: &SyncEntry) -> Option<String> {
    match (&entry.pinned_mode, entry.blocked) {
        (Some(mode), _) => Some(mode.clone()),
        (None, true) => Some(SPAM_MODE.to_owned()),
        (None, false) => None,
    }
}

fn prepare(entry: &SyncEntry) -> Result<Prepared, ()> {
    let pinned = effective_pinned(entry);
    match (&entry.alias, &entry.number) {
        (Some(alias), None) => {
            ContactLabel::new(alias.clone(), entry.label.clone(), pinned.as_deref())
                .map(|label| Prepared::Known(label.with_blocked(entry.blocked)))
                .map_err(|_| ())
        }
        (None, Some(number)) => {
            // Validate label + pinned mode before the vault call; the alias
            // is minted by tokenization. `CALLER-0` is a throwaway placeholder.
            let probe = ContactLabel::new("CALLER-0", entry.label.clone(), pinned.as_deref())
                .map_err(|_| ())?
                .with_blocked(entry.blocked);
            Ok(Prepared::Fresh(probe, number.clone()))
        }
        _ => Err(()),
    }
}

/// `GET /contacts` — lists every synced contact label in alias order.
pub(crate) async fn list(State(state): State<Arc<AppState>>) -> Response {
    let store = LabelStore::new(state.pool().clone());
    let tenant = TenantId::new(state.tenant_id());
    match store.list(tenant).await {
        Ok(contacts) => (StatusCode::OK, Json(ListResponse { contacts })).into_response(),
        Err(err) => {
            tracing::error!(%err, event = "contacts_list_failed", "contact label list failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

/// `GET /contacts/{alias}` — deterministic alias lookup (label + mode).
pub(crate) async fn lookup(
    State(state): State<Arc<AppState>>,
    Path(alias): Path<String>,
) -> Response {
    let store = LabelStore::new(state.pool().clone());
    let tenant = TenantId::new(state.tenant_id());
    match store.lookup(tenant, &alias).await {
        Ok(Some(contact)) => (StatusCode::OK, Json(LookupResponse { contact })).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "contact not found"),
        Err(memory::Error::InvalidAlias) => error(StatusCode::BAD_REQUEST, "invalid alias"),
        Err(err) => {
            tracing::error!(%err, event = "contacts_lookup_failed", "contact label lookup failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

/// `POST /contacts/sync` — upserts labeled contacts. `number` entries are
/// tokenized into the PII vault; `alias` entries are stored directly.
pub(crate) async fn sync(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SyncRequest>,
) -> Response {
    if body.contacts.len() > MAX_SYNC_CONTACTS {
        return error(StatusCode::BAD_REQUEST, "too many contacts");
    }
    let tenant = TenantId::new(state.tenant_id());
    let mut labels: Vec<ContactLabel> = Vec::with_capacity(body.contacts.len());
    let mut tokenized = 0usize;
    for entry in &body.contacts {
        match prepare(entry) {
            Ok(Prepared::Known(label)) => labels.push(label),
            Ok(Prepared::Fresh(probe, number)) => {
                let Some(vault) = state.pii_vault() else {
                    return error(StatusCode::SERVICE_UNAVAILABLE, "pii vault unavailable");
                };
                match vault.tokenize(tenant, &number, None).await {
                    Ok(alias) => {
                        match ContactLabel::new(
                            alias.as_str(),
                            probe.label.clone(),
                            probe.pinned_mode.as_deref(),
                        ) {
                            Ok(label) => {
                                labels.push(label.with_blocked(probe.blocked));
                                tokenized += 1;
                            }
                            Err(_) => {
                                tracing::error!(
                                    event = "contacts_sync_alias_invalid",
                                    "vault returned a non-CALLER alias"
                                );
                                return error(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
                            }
                        }
                    }
                    Err(VaultError::InvalidNumber) => {
                        return error(StatusCode::BAD_REQUEST, "invalid number");
                    }
                    Err(err) => {
                        tracing::error!(%err, event = "contacts_sync_vault_failed", "contact tokenize failed");
                        return error(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
                    }
                }
            }
            Err(()) => return error(StatusCode::BAD_REQUEST, "invalid contact entry"),
        }
    }
    let blocked = labels.iter().filter(|label| label.blocked).count();
    let store = LabelStore::new(state.pool().clone());
    match store.import_aliases(tenant, &labels).await {
        Ok(synced) => {
            tracing::info!(
                synced,
                tokenized,
                blocked,
                event = "contacts_synced",
                "contact labels synced"
            );
            (
                StatusCode::OK,
                Json(SyncResponse {
                    synced,
                    contacts: labels,
                }),
            )
                .into_response()
        }
        Err(err) => {
            tracing::error!(%err, event = "contacts_sync_failed", "contact label import failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}
