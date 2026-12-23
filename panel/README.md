# drusty panel — React + Vite + TypeScript SPA

Single-user admin panel served statically by `admin-api` (T-060). Stack choice
is recorded in ADR-021.

## Scripts

```bash
npm ci --ignore-scripts   # install exactly from package-lock.json
npm run dev               # Vite dev server; proxies /auth, /providers, /calls (non-HTML) to 127.0.0.1:8081
npm run check             # prettier --check + eslint + tsc --noEmit + vitest
npm run build             # tsc --noEmit + vite build → dist/
```

`npm run check` is the CI G-panel gate; `dist/` is what `admin-api` serves
(`Config::panel_dir`, default `panel/dist`, override with `PANEL_DIR`).

## Auth contract (admin-api)

| Method | Path            | Result                                                                                                                                                                                                                |
| ------ | --------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| POST   | `/auth/login`   | `{ password }` → 200 `{ ok: true }` + `Set-Cookie: drusty_session=…; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=43200`; 400 empty/too long; 401 wrong password; 429 after 5 failures per 60 s (`Retry-After`) |
| POST   | `/auth/logout`  | 204, revokes token, clears cookie (`Max-Age=0`)                                                                                                                                                                       |
| GET    | `/auth/session` | 200 `{ authenticated: true }` for session cookie or bearer password, else 401                                                                                                                                         |

Protected API routes accept either a live session cookie or
`Authorization: Bearer <ADMIN_PASSWORD>` (API clients/tests keep working).
`/calls/{call_id}/export` keeps its own optional-bearer contract.

## Live page (`/live`, T-061)

Connects to the frozen v1 WebSocket `GET /live/ws` (same-origin cookie auth;
see `crates/admin-api/README.md` for the payload schema). Shows connection
status, the active call picker when multiple calls are live, metadata
(label/alias, masked number, mode, state), the cost meter (`total_cost_usd`),
a transcript pane with `aria-live="polite"`, and Accept / Take message /
Decline buttons that POST the T-048 endpoints (`48 px` minimum targets,
disabled while a request is pending, success `role="status"` / conflict
`role="alert"` feedback). The client validates every frame and ignores
malformed ones; socket closes reconnect with 1 s → 2 s → 4 s → 5 s backoff and
a fresh `snapshot` resyncs state. Dev server proxies `/live` (WebSocket
included) to `admin-api`.

## Accessibility

- Semantic landmarks (`header`, `nav[aria-label]`, `main`), skip link, ordered
  headings, labelled form input, `role="alert"` login errors, visible focus
  ring, 375 px-friendly flex-wrap navigation, `prefers-reduced-motion` reset.
- Palette contrast (WCAG AA ≥ 4.5:1 verified by hand): text `#111827` on
  `#f7f8fa` ≈ 16.9:1; muted `#4b5563` on `#fff` ≈ 7.6:1; primary `#1d4ed8` on
  `#fff` ≈ 6.9:1; white on primary ≈ 6.9:1; error `#b91c1c` on `#fef2f2` ≈ 6.5:1.
- Live page landmarks/headings, labelled transcript region, 48 px action
  targets, status/alert feedback regions, keyboard-reachable call picker and
  actions, live status contrast (`#065f46` on `#ecfdf5` ≈ 8.0:1).
- axe baseline in `src/test/axe.test.tsx` (jsdom; color-contrast disabled because
  jsdom has no layout): login page, auth shell, login error state, and live
  page with an active call — zero critical violations.
