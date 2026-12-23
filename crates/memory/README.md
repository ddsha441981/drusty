# memory

Call transcripts, summaries and caller history (tenant-scoped).

Architecture spec: `references/architecture-spec.md` §1–§3.

## Scrubbed transcripts + owner export (T-037)

- `TranscriptStore::append(tenant, call_id, role, text)` — every write goes
  through `PiiVault::scrub_text` before SQL and inserts only `text_masked`;
  scrubbed output that still contains a raw 10+ digit run is refused
  (`Error::UnscrubbedText`) and nothing is written. Roles: `caller`,
  `assistant`, `system`.
- Re-id map: the vault boundary (`pii_guard::Vault` encrypted `pii_map`, or
  in-memory per-call `MemoryVault`) — no plaintext re-id table/column.
- `export_call(pool, tenant, call_id, authenticated, vault)` — masked-only by
  default (`masked: true`); only when `authenticated` and a vault is supplied
  are `CALLER-n` alias tokens resolved to raw numbers for the owner
  (`masked: false`); resolution failures leave the alias masked.
- G8 tests (`tests/storage_g8.rs`, need `DATABASE_URL`): fixture writes,
  `SELECT text_masked` + row-dump grep for zero raw sequences, schema re-id/raw
  column absence, unauth/auth export, malicious raw vault refusal.
