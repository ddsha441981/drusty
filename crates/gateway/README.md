# gateway

Call gateway: TwiML webhook, Media Streams WebSocket and session orchestration.

## Config (T-005)

`src/config.rs` — typed, layered config with `tokio::watch` hot-reload.

- Resolution chain: `tenant override → owner prefs → mode defaults → code defaults`
  (v1 wires code defaults + mode defaults; the `Overlay` type serves all layers).
- `Store::reload(layers)` re-resolves and broadcasts a new snapshot; subscribers
  read via `subscribe()` / `next_change()`.
- Secrets (`MASTER_KEY`, `DATABASE_URL`, `ADMIN_PASSWORD`) come from env only
  (`Secrets::from_env`); config overlays reject unknown keys.
- Admin-api override path (later): validate payload → `Overlay` → persist
  override layer → rebuild layer list → `Store::reload`.

Architecture spec: `references/architecture-spec.md` §6.
