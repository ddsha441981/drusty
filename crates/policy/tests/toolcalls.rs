//! T-036 alias-only tool-call resolution tests (QA: `cargo test -p policy
//! toolcalls`).

use pii_guard::MemoryVault;
use policy::tools::{ToolCall, TRANSFER_TOOL};
use policy::{
    check_policy, tool_schema, ActionEvent, ActionLayer, NotifyKind, SchemaError, ToolAction,
    TransferPolicy, TransferRejectReason,
};
use ports::pii_vault::{CallerAlias, Error as VaultError, PiiVault, TenantId};
use uuid::Uuid;

fn tenant() -> TenantId {
    TenantId::new(Uuid::from_u128(1))
}

fn envelope(alias: &str) -> String {
    format!(r#"{{"name":"transfer_to","arguments":{{"alias":"{alias}"}}}}"#)
}

#[test]
fn toolcalls_schema_exposes_alias_typed_transfer_tool() {
    let schema = tool_schema();
    let tool = &schema[0]["function"];
    assert_eq!(tool["name"], TRANSFER_TOOL);
    assert_eq!(tool["parameters"]["properties"]["alias"]["type"], "string");
    assert_eq!(
        tool["parameters"]["properties"]["alias"]["pattern"],
        "^CALLER-[0-9]+$"
    );
    assert_eq!(tool["parameters"]["required"][0], "alias");
    assert_eq!(tool["parameters"]["additionalProperties"], false);
    // Target/phone parameters do not exist in the schema.
    assert!(tool["parameters"]["properties"].get("target").is_none());
    assert!(tool["parameters"]["properties"].get("number").is_none());
}

#[test]
fn toolcalls_schema_accepts_valid_alias_and_rejects_bad_shapes() {
    assert_eq!(
        ToolCall::parse(&envelope("CALLER-42")).ok(),
        Some(ToolCall::TransferTo {
            alias: CallerAlias::new("CALLER-42")
        })
    );
    // arguments as JSON-encoded string (provider function-call payload).
    assert_eq!(
        ToolCall::parse(r#"{"name":"transfer_to","arguments":"{\"alias\":\"CALLER-1\"}"}"#).ok(),
        Some(ToolCall::TransferTo {
            alias: CallerAlias::new("CALLER-1")
        })
    );
    for bad in [
        r#"{"name":"transfer_to","arguments":{"alias":"OWNER"}}"#,
        r#"{"name":"transfer_to","arguments":{"alias":"caller-1"}}"#,
        r#"{"name":"transfer_to","arguments":{"alias":"CALLER-"}}"#,
        r#"{"name":"transfer_to","arguments":{"alias":"CALLER-1a"}}"#,
    ] {
        assert!(
            matches!(ToolCall::parse(bad), Err(SchemaError::InvalidAlias)),
            "expected InvalidAlias for {bad}"
        );
    }
    assert!(matches!(
        ToolCall::parse(r#"{"name":"dial","arguments":{"alias":"CALLER-1"}}"#),
        Err(SchemaError::UnknownTool)
    ));
    assert!(matches!(
        ToolCall::parse(r#"{"name":"transfer_to","arguments":{"alias":"CALLER-1","x":"y"}}"#),
        Err(SchemaError::UnexpectedArgument)
    ));
    assert!(matches!(
        ToolCall::parse(r#"{"name":"transfer_to","arguments":{}}"#),
        Err(SchemaError::MissingArgument("alias"))
    ));
    assert!(matches!(
        ToolCall::parse(r#"{"name":"transfer_to","arguments":"not-json"}"#),
        Err(SchemaError::InvalidArguments)
    ));
    assert!(matches!(
        ToolCall::parse("not json"),
        Err(SchemaError::InvalidJson(_))
    ));
}

#[test]
fn toolcalls_raw_number_string_in_llm_output_is_rejected_by_schema() {
    let raw_calls = [
        r#"{"name":"transfer_to","arguments":{"alias":"9876543210"}}"#,
        r#"{"name":"transfer_to","arguments":{"alias":"+91 98765 43210"}}"#,
        r#"{"name":"transfer_to","arguments":{"alias":"98765-43210"}}"#,
        r#"{"name":"transfer_to","arguments":{"alias":"CALLER-9876543210"}}"#,
        r#"{"name":"transfer_to","arguments":"{\"alias\":\"+91 98765 43210\"}"}"#,
    ];
    for raw in raw_calls {
        let parsed = ToolCall::parse(raw);
        assert!(
            matches!(parsed, Err(SchemaError::RawNumberRejected)),
            "expected RawNumberRejected for {raw}, got {parsed:?}"
        );
        if let Err(err) = parsed {
            // Error text never echoes the raw digits.
            let text = err.to_string();
            assert!(!text.contains("9876543210"), "raw digits in error: {text}");
            assert!(!text.contains("98765"), "raw digits in error: {text}");
        }
    }
    // Raw number hidden in an extra field is also rejected (not just alias).
    assert!(matches!(
        ToolCall::parse(
            r#"{"name":"transfer_to","arguments":{"alias":"CALLER-1"},"target":"9876543210"}"#
        ),
        Err(SchemaError::RawNumberRejected)
    ));
}

#[tokio::test]
async fn toolcalls_resolution_happy_path_owner_approval_with_resolved_target() {
    let vault = MemoryVault::new();
    let raw = "9876543210";
    let tokenized = vault.tokenize(tenant(), raw, None).await;
    assert_eq!(tokenized.as_ref().ok(), Some(&CallerAlias::new("CALLER-1")));
    let Ok(alias) = tokenized else {
        return;
    };

    let call = ToolCall::parse(&envelope(alias.as_str()));
    assert!(matches!(call, Ok(ToolCall::TransferTo { .. })));
    let Ok(call) = call else {
        return;
    };
    // ADR-007 v1 policy gate: brain transfer never auto-dials.
    assert_eq!(check_policy(&call), TransferPolicy::OwnerApprovalRequired);

    let layer = ActionLayer::new(&vault);
    let outcome = layer.execute(tenant(), &call).await;
    match &outcome.action {
        ToolAction::RequestOwnerApproval {
            alias: resolved_alias,
            target,
        } => {
            assert_eq!(resolved_alias, &alias);
            assert_eq!(target.reveal(), raw);
        }
        other => assert!(
            matches!(other, ToolAction::RequestOwnerApproval { .. }),
            "unexpected action: {other:?}"
        ),
    }
    assert_eq!(
        outcome.events,
        vec![ActionEvent::NotifyOwner {
            alias: Some(alias.clone()),
            kind: NotifyKind::TransferRequiresApproval,
        }]
    );
    // Debug output of the outcome never exposes the resolved raw target.
    let dump = format!("{outcome:?}");
    assert!(!dump.contains(raw), "raw digits leaked in Debug: {dump}");
    assert!(dump.contains("ResolvedTarget(<redacted>)"), "dump: {dump}");
}

#[tokio::test]
async fn toolcalls_unknown_alias_fails_safe_no_dial_and_notifies_owner() {
    let vault = MemoryVault::new();
    let unknown = CallerAlias::new("CALLER-99");
    let call = ToolCall::TransferTo {
        alias: unknown.clone(),
    };
    let layer = ActionLayer::new(&vault);
    let outcome = layer.execute(tenant(), &call).await;
    assert_eq!(
        outcome.action,
        ToolAction::FallbackToMessageTaking {
            alias: Some(unknown.clone()),
            reason: TransferRejectReason::UnknownAlias,
        }
    );
    assert!(
        !matches!(outcome.action, ToolAction::RequestOwnerApproval { .. }),
        "no dial/approval on unknown alias"
    );
    assert!(outcome.events.contains(&ActionEvent::NotifyOwner {
        alias: Some(unknown.clone()),
        kind: NotifyKind::TransferRejected {
            reason: TransferRejectReason::UnknownAlias,
        },
    }));
    assert!(outcome.events.contains(&ActionEvent::ContinueMessageTaking));
}

#[tokio::test]
async fn toolcalls_schema_rejected_raw_number_fails_safe_through_action_layer() {
    let vault = MemoryVault::new();
    let layer = ActionLayer::new(&vault);
    let outcome = layer.execute_json(tenant(), &envelope("9876543210")).await;
    assert_eq!(
        outcome.action,
        ToolAction::FallbackToMessageTaking {
            alias: None,
            reason: TransferRejectReason::SchemaRejected,
        }
    );
    assert!(outcome.events.contains(&ActionEvent::ContinueMessageTaking));
    assert!(outcome.events.iter().any(|event| matches!(
        event,
        ActionEvent::NotifyOwner {
            kind: NotifyKind::TransferRejected {
                reason: TransferRejectReason::SchemaRejected
            },
            ..
        }
    )));
    let dump = format!("{outcome:?}");
    assert!(!dump.contains("9876543210"), "raw digits leaked: {dump}");
}

struct FailingVault;

#[async_trait::async_trait]
impl PiiVault for FailingVault {
    async fn tokenize(
        &self,
        _tenant: TenantId,
        _raw: &str,
        _label: Option<ports::pii_vault::Label>,
    ) -> Result<CallerAlias, VaultError> {
        Err(VaultError::Encrypt)
    }

    async fn resolve(&self, _tenant: TenantId, _alias: &CallerAlias) -> Result<String, VaultError> {
        Err(VaultError::Storage("db down".into()))
    }

    async fn scrub_text(&self, _tenant: TenantId, _text: &str) -> Result<String, VaultError> {
        Err(VaultError::Decrypt)
    }
}

#[tokio::test]
async fn toolcalls_vault_error_fails_safe_with_notify_event() {
    let layer = ActionLayer::new(&FailingVault);
    let alias = CallerAlias::new("CALLER-7");
    let call = ToolCall::TransferTo {
        alias: alias.clone(),
    };
    let outcome = layer.execute(tenant(), &call).await;
    assert_eq!(
        outcome.action,
        ToolAction::FallbackToMessageTaking {
            alias: Some(alias.clone()),
            reason: TransferRejectReason::VaultUnavailable,
        }
    );
    assert!(outcome.events.contains(&ActionEvent::NotifyOwner {
        alias: Some(alias),
        kind: NotifyKind::TransferRejected {
            reason: TransferRejectReason::VaultUnavailable,
        },
    }));
    assert!(outcome.events.contains(&ActionEvent::ContinueMessageTaking));
}
