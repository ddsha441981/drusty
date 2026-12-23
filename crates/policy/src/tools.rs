//! Alias-only brain tool calls and the action-layer resolver (T-036; ADR-007,
//! ADR-015).
//!
//! The brain never names a dial target: the tool schema only accepts a vault
//! alias (`CALLER-n`), raw phone-number-like strings are rejected at the
//! schema gate, and [`ActionLayer`] is the only place an alias is resolved
//! through [`PiiVault`]. ADR-007 zero auto-transfer means a resolved request
//! is routed to owner approval (never dialled automatically); an unknown
//! alias or vault failure fails safe to message-taking with an owner
//! notification event.

use std::fmt;

use ports::pii_vault::{CallerAlias, Error as VaultError, PiiVault, TenantId};
use serde_json::{json, Value};
use thiserror::Error;

/// Name of the alias-addressed transfer tool exposed to the brain.
pub const TRANSFER_TOOL: &str = "transfer_to";

/// Maximum alias length accepted by the schema gate (defensive input cap).
const MAX_ALIAS_LEN: usize = 64;

/// JSON schema for the brain-facing tools (OpenAI-compatible `tools` array).
///
/// `transfer_to` takes exactly one string argument, `alias`, constrained to
/// `^CALLER-[0-9]+$` — raw phone numbers cannot be expressed by the schema.
pub fn tool_schema() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": TRANSFER_TOOL,
                "description": "Request a transfer to a contact. Identify the target only by its vault alias; raw phone numbers are forbidden and rejected.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "alias": {
                            "type": "string",
                            "description": "Vault alias in the form CALLER-n returned by the vault.",
                            "pattern": "^CALLER-[0-9]+$"
                        }
                    },
                    "required": ["alias"],
                    "additionalProperties": false
                }
            }
        }
    ])
}

/// Validated brain tool call. Alias-typed: there is no variant or field that
/// can carry a raw phone number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCall {
    /// Request a transfer to the contact identified by a vault alias.
    TransferTo {
        /// Vault alias (`CALLER-n`), the only dial-target reference the brain
        /// may emit.
        alias: CallerAlias,
    },
}

/// Schema/parse rejection for LLM tool-call output. Messages never echo
/// argument values (no raw numbers in error text or logs).
#[derive(Debug, Error)]
pub enum SchemaError {
    /// Envelope was not valid JSON.
    #[error("tool call is not valid JSON")]
    InvalidJson(#[from] serde_json::Error),
    /// Envelope was not an object with `name` and `arguments`.
    #[error("tool call must be an object with a string name and arguments")]
    InvalidEnvelope,
    /// Envelope named a tool that is not in the schema.
    #[error("unknown tool")]
    UnknownTool,
    /// A raw phone-number-like digit sequence appeared in the arguments.
    #[error("raw phone number is forbidden in tool arguments")]
    RawNumberRejected,
    /// A required argument was absent.
    #[error("missing required argument: {0}")]
    MissingArgument(&'static str),
    /// Arguments contained a field not in the schema.
    #[error("unexpected argument")]
    UnexpectedArgument,
    /// An argument had the wrong JSON type.
    #[error("argument {0} has the wrong type")]
    InvalidArgumentType(&'static str),
    /// `arguments` was neither a JSON object nor a JSON-encoded object.
    #[error("tool arguments must be a JSON object")]
    InvalidArguments,
    /// Alias was not of the `CALLER-n` shape.
    #[error("argument alias must be a vault alias (CALLER-n)")]
    InvalidAlias,
}

impl ToolCall {
    /// Parses and validates raw LLM tool-call JSON.
    ///
    /// Accepted envelope: `{"name":"transfer_to","arguments":{"alias":"CALLER-1"}}`
    /// (`arguments` may also be a JSON-encoded string, matching provider
    /// function-call payloads). Any raw phone-number-like sequence anywhere
    /// in the envelope is rejected as [`SchemaError::RawNumberRejected`].
    pub fn parse(raw: &str) -> Result<Self, SchemaError> {
        let envelope: Value = serde_json::from_str(raw)?;
        if contains_raw_number(&envelope) {
            return Err(SchemaError::RawNumberRejected);
        }
        let object = envelope.as_object().ok_or(SchemaError::InvalidEnvelope)?;
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .ok_or(SchemaError::InvalidEnvelope)?;
        let arguments_value = match object.get("arguments") {
            Some(Value::Object(map)) => Value::Object(map.clone()),
            Some(Value::String(encoded)) => {
                serde_json::from_str::<Value>(encoded).map_err(|_| SchemaError::InvalidArguments)?
            }
            Some(_) => return Err(SchemaError::InvalidArguments),
            None => return Err(SchemaError::MissingArgument("arguments")),
        };
        if contains_raw_number(&arguments_value) {
            return Err(SchemaError::RawNumberRejected);
        }
        let arguments = arguments_value
            .as_object()
            .ok_or(SchemaError::InvalidArguments)?;
        if name != TRANSFER_TOOL {
            return Err(SchemaError::UnknownTool);
        }
        for key in arguments.keys() {
            if key != "alias" {
                return Err(SchemaError::UnexpectedArgument);
            }
        }
        let alias_value = arguments
            .get("alias")
            .ok_or(SchemaError::MissingArgument("alias"))?;
        let alias_text = alias_value
            .as_str()
            .ok_or(SchemaError::InvalidArgumentType("alias"))?;
        Ok(Self::TransferTo {
            alias: parse_alias(alias_text)?,
        })
    }
}

fn parse_alias(value: &str) -> Result<CallerAlias, SchemaError> {
    if value.len() > MAX_ALIAS_LEN {
        return Err(SchemaError::InvalidAlias);
    }
    let digits = value
        .strip_prefix("CALLER-")
        .ok_or(SchemaError::InvalidAlias)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(SchemaError::InvalidAlias);
    }
    Ok(CallerAlias::new(value))
}

fn contains_raw_number(value: &Value) -> bool {
    match value {
        Value::String(text) => has_raw_digit_run(text),
        Value::Array(items) => items.iter().any(contains_raw_number),
        Value::Object(map) => map.values().any(contains_raw_number),
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

/// True when the text contains a phone-number-like run: 10+ digits allowing
/// common written separators (space, tab, dot, dash, plus) between digits.
fn has_raw_digit_run(text: &str) -> bool {
    let mut digits = 0usize;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            digits += 1;
            if digits >= 10 {
                return true;
            }
        } else if !matches!(ch, ' ' | '\t' | '.' | '-' | '+') {
            digits = 0;
        }
    }
    false
}

/// ADR-007 transfer policy gate result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferPolicy {
    /// v1 zero auto-transfer: a brain-initiated transfer never dials
    /// autonomously; the owner must approve (tap) before any transfer.
    OwnerApprovalRequired,
}

/// Evaluates the policy gate for a validated tool call (ADR-007).
pub fn check_policy(_call: &ToolCall) -> TransferPolicy {
    TransferPolicy::OwnerApprovalRequired
}

/// Resolved dial target wrapper. `Debug` is redacted so action outcomes can
/// be logged/inspected without leaking raw digits; the raw value is readable
/// only via [`ResolvedTarget::reveal`] in the action/dial path.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedTarget(String);

impl ResolvedTarget {
    fn new(raw: String) -> Self {
        Self(raw)
    }

    /// Reveals the raw dial target — action layer only; never log or emit it.
    pub fn reveal(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ResolvedTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ResolvedTarget(<redacted>)")
    }
}

/// Why a transfer request took the fail-safe path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferRejectReason {
    /// Alias is not present in the tenant's vault.
    UnknownAlias,
    /// Vault lookup failed (storage/crypto/validation error).
    VaultUnavailable,
    /// LLM output failed schema validation (e.g. raw number as alias).
    SchemaRejected,
}

/// Resulting action for a tool call. There is no auto-dial variant in v1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolAction {
    /// ADR-007: owner approval is required; no autonomous dial. The target
    /// alias was resolved through the vault for the approval flow.
    RequestOwnerApproval {
        /// Target alias referenced by the brain.
        alias: CallerAlias,
        /// Resolved dial target (redacted in `Debug`).
        target: ResolvedTarget,
    },
    /// Fail-safe: no transfer, message-taking continues, owner notified.
    FallbackToMessageTaking {
        /// Alias involved, when it was known/validated.
        alias: Option<CallerAlias>,
        /// Why the transfer was refused.
        reason: TransferRejectReason,
    },
}

/// Why the owner is being notified (events carry aliases only, never raw
/// numbers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyKind {
    /// A valid transfer request needs the owner's approval (owner tap).
    TransferRequiresApproval,
    /// A transfer request failed safe; message-taking continues.
    TransferRejected {
        /// Failure reason.
        reason: TransferRejectReason,
    },
}

/// Events emitted by the action layer for the event bus / outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionEvent {
    /// High-priority owner notification (alias-only payload).
    NotifyOwner {
        /// Alias associated with the event, when available.
        alias: Option<CallerAlias>,
        /// Notification kind/reason.
        kind: NotifyKind,
    },
    /// The call stays in message-taking after a failed transfer request.
    ContinueMessageTaking,
}

/// Outcome of handling one brain tool call in the action layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionOutcome {
    /// Action to carry out (owner-approval request or fail-safe fallback).
    pub action: ToolAction,
    /// Events to publish (owner notification, message-taking continuation).
    pub events: Vec<ActionEvent>,
}

/// Action-layer resolver for brain tool calls; the only component allowed to
/// turn an alias into a raw dial target (ADR-015).
pub struct ActionLayer<'a> {
    vault: &'a dyn PiiVault,
}

impl<'a> ActionLayer<'a> {
    /// Creates an action layer resolving aliases through `vault`.
    pub fn new(vault: &'a dyn PiiVault) -> Self {
        Self { vault }
    }

    /// Parses raw LLM tool-call JSON, then executes it. Schema failures fail
    /// safe (no dial, message-taking continues, owner notified).
    pub async fn execute_json(&self, tenant: TenantId, raw: &str) -> ActionOutcome {
        match ToolCall::parse(raw) {
            Ok(call) => self.execute(tenant, &call).await,
            Err(err) => {
                tracing::warn!(
                    %err,
                    event = "tool_call_schema_rejected",
                    "brain tool call rejected by schema; falling back to message-taking"
                );
                fail_safe(None, TransferRejectReason::SchemaRejected)
            }
        }
    }

    /// Executes a validated tool call: policy gate first, then vault
    /// resolution. Unknown aliases and vault errors fail safe.
    pub async fn execute(&self, tenant: TenantId, call: &ToolCall) -> ActionOutcome {
        match check_policy(call) {
            TransferPolicy::OwnerApprovalRequired => match call {
                ToolCall::TransferTo { alias } => self.resolve_transfer(tenant, alias).await,
            },
        }
    }

    async fn resolve_transfer(&self, tenant: TenantId, alias: &CallerAlias) -> ActionOutcome {
        match self.vault.resolve(tenant, alias).await {
            Ok(raw) => ActionOutcome {
                action: ToolAction::RequestOwnerApproval {
                    alias: alias.clone(),
                    target: ResolvedTarget::new(raw),
                },
                events: vec![ActionEvent::NotifyOwner {
                    alias: Some(alias.clone()),
                    kind: NotifyKind::TransferRequiresApproval,
                }],
            },
            Err(err) => {
                let reason = match err {
                    VaultError::UnknownAlias => TransferRejectReason::UnknownAlias,
                    _ => TransferRejectReason::VaultUnavailable,
                };
                tracing::warn!(
                    %err,
                    alias = %alias,
                    event = "tool_call_alias_unresolved",
                    "alias resolution failed; falling back to message-taking"
                );
                fail_safe(Some(alias.clone()), reason)
            }
        }
    }
}

fn fail_safe(alias: Option<CallerAlias>, reason: TransferRejectReason) -> ActionOutcome {
    ActionOutcome {
        action: ToolAction::FallbackToMessageTaking {
            alias: alias.clone(),
            reason,
        },
        events: vec![
            ActionEvent::NotifyOwner {
                alias: alias.clone(),
                kind: NotifyKind::TransferRejected { reason },
            },
            ActionEvent::ContinueMessageTaking,
        ],
    }
}
