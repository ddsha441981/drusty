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

## Contact labels + deterministic lookup (T-042)

- `ContactLabel { alias, label, pinned_mode }` — alias-based row shape (`Serialize` safe: alias/label/pinned only). `ContactLabel::new` trims fields and validates: alias must be `CALLER-<digits>`, label non-empty/≤64 chars and free of raw 10+ digit runs, `pinned_mode` is an optional lowercase mode-config slug (known 8 modes or config-only custom modes).
- `LabelStore::new(pool)` — CRUD over `contact_labels`: `upsert`, `get`, `list`, `delete`; every read validates stored rows; `get`/`lookup`/`delete` reject raw-number aliases with `Error::InvalidAlias`.
- `LabelStore::lookup(tenant, alias)` — deterministic number-first lookup returning `LabelLookup { alias, label, pinned_mode, mode }`: `pinned_mode` wins, else case-insensitive `mode_for_label` mapping (`family`, `friend`, `girlfriend`, `interview`/`hr`, canonical mode names); unknown labels return the label with `mode: None`; unknown alias returns `None`. Runs before any speech classifier (ADR-016).
- `LabelStore::import_aliases(tenant, entries)` — import stub for companion-app contact sync (T-072): validates every alias-only entry first and upserts all rows in one transaction (atomic; returns count).
- `scripts/seed-contact-labels.sql` — idempotent personal-tenant seed of `CALLER-1`…`CALLER-4` labels with one pinned mode, aliases only.
- Tests: `cargo test -p memory labels` (unit validation/mapping/Serialize + Postgres CRUD/lookup/import/raw rejection; skips DB test without `DATABASE_URL`).
