# policy

Mode registry, call-flow control and decision-engine rules.

Architecture spec: `references/architecture-spec.md` §1–§3.

## Alias-only tool calls (T-036)

- `tool_schema()` — OpenAI-compatible tool definition for `transfer_to(alias)`; the only parameter is `alias` with pattern `^CALLER-[0-9]+$` (`additionalProperties: false`). No dial-target/phone field exists.
- `ToolCall::parse(raw)` — validates LLM tool-call JSON (object or JSON-encoded `arguments`) into `ToolCall::TransferTo { alias: CallerAlias }`; rejects unknown tools, extra/missing fields, malformed aliases, and any raw phone-number-like sequence (`SchemaError::RawNumberRejected`). Error text never echoes argument values.
- `check_policy(&call)` — ADR-007 v1 gate returns `TransferPolicy::OwnerApprovalRequired`: the brain never auto-dials.
- `ActionLayer::new(&dyn PiiVault).execute(tenant, &call)` (or `execute_json`) — resolves the alias via the vault after the policy gate. Happy path returns `ToolAction::RequestOwnerApproval { alias, target: ResolvedTarget }` (Debug redacted; `reveal()` is action-layer only) + `ActionEvent::NotifyOwner { kind: TransferRequiresApproval }`. Unknown alias/vault error/schema rejection fail safe to `ToolAction::FallbackToMessageTaking` + `NotifyOwner { kind: TransferRejected { reason } }` + `ContinueMessageTaking` — no dial, message-taking continues.
- Tests: `tests/toolcalls.rs` (`cargo test -p policy toolcalls`).

## Mode config repository, registry and hot-reload (T-039)

- `ModeKind` — eight known modes (`normal`, `anonymous`, `interview`, `family`, `friend`, `girlfriend`, `other`, `spam`) with `ALL`, `as_str`, `from_name`, and lossless conversions to/from `domain_core::Mode`. `ModeKind::from_name` returns `None` for custom config names.
- `ModeConfig` — config object `{ name, system_prompt, voice, rate, language_mix, policy, context_card }`; `new`/`validate` enforce a lowercase slug name, non-empty prompts/voice/context card with input caps, finite rate `0.5..=2.0`, and a strict `ModePolicy` schema. `LanguageMix` is `hinglish|hindi|english`.
- `ModePolicy` — strict JSON schema `{ detail_sharing: none|availability_only|full, transfer: owner_approval|never, take_message, schedule_callback }`; `from_json` rejects unknown fields, bad enum values, missing fields and non-objects with `ModeError::InvalidPolicy`. There is no automatic-transfer variant (ADR-007).
- `ModeSnapshot` — immutable lookup set keyed by config name: `get(ModeKind)`, `get_by_name(&str)` (custom rows are config-only), `len`, `is_empty`, `names`, `iter`.
- `ModeRegistry` — `tokio::watch`-backed registry: `new` validates and rejects duplicate names (`DuplicateMode`), `from_db(pool, tenant)` loads the tenant's enabled rows, `current()` returns the current `Arc<ModeSnapshot>`, `subscribe()`/`next_change()` observe reloads, `reload(configs)` validates the full candidate set before swapping; a failed reload leaves the active snapshot untouched and logs `modes_reloaded` on success.
- `load_configs(pool, tenant)` — reads enabled `modes` rows (`policy::text`) for the tenant and parses/validates each row; a malformed policy row returns `ModeError::InvalidPolicy` instead of dropping a mode.
- Migration `0004_mode_configs` creates the `modes` table (tenant-scoped, RLS policy stub, rate check, unique `(tenant_id, name)`) and seeds the eight modes for the personal tenant; Tier-3 prompts (girlfriend/other/spam) are explicitly `PLACEHOLDER`-marked (ADR-016).
- Tests: `cargo test -p policy modes` (unit) and `cargo test -p policy modes_db` (Postgres; skips without `DATABASE_URL`).
