# policy

Mode registry, call-flow control and decision-engine rules.

Architecture spec: `references/architecture-spec.md` §1–§3.

## Alias-only tool calls (T-036)

- `tool_schema()` — OpenAI-compatible tool definition for `transfer_to(alias)`; the only parameter is `alias` with pattern `^CALLER-[0-9]+$` (`additionalProperties: false`). No dial-target/phone field exists.
- `ToolCall::parse(raw)` — validates LLM tool-call JSON (object or JSON-encoded `arguments`) into `ToolCall::TransferTo { alias: CallerAlias }`; rejects unknown tools, extra/missing fields, malformed aliases, and any raw phone-number-like sequence (`SchemaError::RawNumberRejected`). Error text never echoes argument values.
- `check_policy(&call)` — ADR-007 v1 gate returns `TransferPolicy::OwnerApprovalRequired`: the brain never auto-dials.
- `ActionLayer::new(&dyn PiiVault).execute(tenant, &call)` (or `execute_json`) — resolves the alias via the vault after the policy gate. Happy path returns `ToolAction::RequestOwnerApproval { alias, target: ResolvedTarget }` (Debug redacted; `reveal()` is action-layer only) + `ActionEvent::NotifyOwner { kind: TransferRequiresApproval }`. Unknown alias/vault error/schema rejection fail safe to `ToolAction::FallbackToMessageTaking` + `NotifyOwner { kind: TransferRejected { reason } }` + `ContinueMessageTaking` — no dial, message-taking continues.
- Tests: `tests/toolcalls.rs` (`cargo test -p policy toolcalls`).
