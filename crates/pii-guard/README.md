# pii-guard

PII vault (AES-GCM), CallerAlias tokens, inbound tokenization and outbound scrubber.

Architecture spec: `references/architecture-spec.md` §1–§3.

## Vault (T-033)

- `ports::pii_vault`: `PiiVault` trait (`tokenize`, `resolve`, `scrub_text`),
  `TenantId`, `CallerAlias`, `Label`, typed `Error`. Raw numbers cross the port
  as `&str`/`String` because the `RawNumber` newtype is `pub(crate)` inside
  `pii-guard` (ADR-015 type-hiding — the port cannot name it).
- `pii_guard::vault::Vault`: Postgres store over `pii_map`, AES-256-GCM
  (`enc_real` = nonce‖ciphertext) keyed by `MASTER_KEY` (base64 32 bytes),
  tenant-scoped queries, idempotent `CALLER-n` aliases, `resolve` for the
  action layer only.
- `pii_guard::memory_vault::MemoryVault`: process-local implementation for
  tests and the per-call re-id map.
- `scrub_text`: regex-free digit-run masker (first 2 + `x`s + last 4).
- `RawNumber` is `pub(crate)`; the `compile_fail` doctest in `src/lib.rs` is
  the visibility gate. `cargo test -p pii-guard` runs unit + doc tests;
  `tests/vault_db.rs` runs when `DATABASE_URL` is set.

## Outbound scrubber (T-035)

- `Scrubber` (`src/scrub.rs`): compiled-once regex pass masking contiguous
  10+ digit runs, IN mobiles and written variants (spaces/dashes/dots, `+91`
  or `0` prefix) to first-2 + x-fill + last-4 tokens (`98xxxx3210`); short
  digits are preserved.
- Owner self-number: `Scrubber::with_owner(Some(number))` (also
  `Vault::with_owner` / `MemoryVault::with_owner`) masks the owner's digits in
  every common format, including the 10-digit tail of a `+91` number.
- Optional model scan: `Scrubber::with_model_scan(true)` +
  `scrub_with_scan(text, &dyn ResidueScan)`. Low-confidence lines (≥4 spoken
  digit words en/hi or 6+ digit partial runs) go to the hook after the regex
  pass; `BrainResidueScanner` wraps a `ports::Brain` (Classify route). Scanner
  errors keep the regex-scrubbed line and scanner output is regex-scrubbed
  again.
- Corpus + latency: `tests/scrub_corpus.rs` (14 Hinglish/English fixtures,
  1000 synthetic mobiles, short-digit preservation, p95 < 20 ms with logged
  latency line).

## Redacted resume card (T-041; ADR-015, security-privacy §3)

- `CandidateCard::from_raw(raw)` (`src/resume.rs`): builds the only resume
  text allowed into a mode context card. Lines containing a phone number
  (reusing the scrubber's phone regex), an email address or a contact/profile
  URL (`http(s)://`, `www.`, `linkedin.com/`) are dropped entirely — contact
  labels like `Email:` cannot survive. Blank lines are removed, professional
  lines are kept, and the card is capped at `MAX_RESUME_CARD_CHARS` (2000)
  characters on a char boundary.
- `contains_contact_details(text)`: boundary check used by policy-answer
  validation (true for phone/email/contact URL lines).
- `Debug` prints `CandidateCard(<redacted>)`; card contents never enter logs
  or errors through formatting.
- Tests: `cargo test -p pii-guard resume` (contact lines dropped, professional
  content kept, empty/contact-only input safe, char-boundary cap, debug
  redaction).
