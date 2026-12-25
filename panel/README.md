# drusty panel — React + Vite + TypeScript SPA

Single-user admin panel served statically by `admin-api` (T-060). Stack choice
is recorded in ADR-021.

## Scripts

```bash
npm ci --ignore-scripts   # install exactly from package-lock.json
npm run dev               # Vite dev server; proxies /auth, /providers, /keys, /routes, /modes, /feedback, /calls, /budgets, /health, /live (non-HTML) to 127.0.0.1:8081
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

## Providers page (`/providers`, T-062)

Loads `GET /providers`, `/keys/health` and `/routes` together. Provider cards
show status/enabled chips, base URL/kind/priority/weight, masked keys
(`****last4` only — the API never returns plaintext or ciphertext) with an
Add provider form, per-card Edit form, Rotate key form (password input,
`autocomplete="off"`, cleared after submit), Disable/Enable and Test
connection (T-022 ping with inline `role="status"` result). Route priority is
a per-task list with HTML5 drag-drop plus Move up / Move down buttons
(keyboard path, 48 px targets) that `PUT /routes/{task}/order` and announce
the saved order. The Key health table lists requests/errors/cooldown-until per
masked key in a horizontal scroll container. Client-side validation mirrors
the admin-api bounds; errors are tied to inputs via `aria-describedby` and
`aria-invalid`. Tests (`src/test/ProvidersPage.test.tsx`) drive CRUD, ping,
reorder (buttons + drag-drop), validation and a DOM/response audit proving
no submitted secret ever appears in the DOM or in any response body; the
Providers page is also in the axe baseline.

## Modes page (`/modes`, T-063)

Loads `GET /modes` and `GET /feedback/stats`. The left list shows all modes
(voice/rate/language meta, Enabled/Disabled chip, enable checkbox that `PUT`s
`{ enabled }` and announces the change); selecting a mode opens the editor:
persona name, system prompt, context card, voice, rate, language mix, and
policy fields (detail sharing, transfer, take message, callback slot, caller
memory depth). The Prompt version block shows the current
`policy::prompt_version` key, last update time and a feedback stub counting
only the bucket matching that version (older versions hide, new prompts show
"No feedback yet"). Save sends the full update; client validation mirrors
admin-api bounds with `aria-invalid`/`aria-describedby` errors, a `role="alert"`
summary, and a `role="status"` notice including the new prompt version.
Tests (`src/test/ModesPage.test.tsx`) cover the 8-mode list, edit + version
change, validation, enable toggle, initial disabled state, voice/policy edits
and server errors; the Modes page is in the axe baseline.

## Calls page (`/calls`, T-064)

Lists calls from `GET /calls` (newest first) with mode/feedback/date filters
and 20-per-page pagination (`CallsFilters`, `CallsTable`, `CallsPager`).
Selecting **View** loads `GET /calls/{id}` into the detail panel showing
summary, action items, reason, feedback (rating + prompt version) and the
masked transcript (`text_masked` only — the client never receives or renders
raw numbers; the DOM audit in tests asserts a raw number appears nowhere).
The transcript search form hits `GET /calls/search?q=` and renders matching
masked lines with **Open call** buttons; empty results, blank query and the
server's raw-number rejection surface as explicit messages. Tests
(`src/test/CallsPage.test.tsx`) cover list + detail masking, filter query
strings + reset, pagination bounds, search hit/open/empty/error, empty list
and empty detail sections; the Calls page is in the axe baseline.

## Budgets page (`/budgets`, T-065)

Loads `GET /budgets` (config + current spend) and `PUT /budgets` (full
config replace). The "Current spend vs caps" card shows, per scope
(tenant-wide + the four metered tasks), daily/monthly spend against the cap
as native `<progress>` bars with text labels (percent, spent, cap) and a
**Table** toggle that swaps the bars for a semantic table (the accessible
alternative). The "Caps and rules" form edits tenant and per-task daily/monthly
USD caps (blank = uncapped), the alert threshold percentage (stored as a
0–1 fraction) and the auto-degrade rule (`degrade_ladder` / `message_only` /
`alert_only`). Client validation rejects zero/negative caps and out-of-range
thresholds with `aria-invalid`/`aria-describedby` errors and a `role="alert"`
summary; saves announce a `role="status"` notice and re-render with the
server response. Tests (`src/test/BudgetsPage.test.tsx`) cover bars + table
toggle, save payload, clearing caps, validation, server error and load
failure; the Budgets page is in the axe baseline.

## Health page (`/health`, T-066)

Polls `GET /health` every 5 s (`useHealthConsole`) with a manual **Refresh**
button and shows: **Watchdog** (state chip, rolling p95 vs budget, samples,
sustain and transition events, or an unavailable state), **Retention last
run** (timestamp + deleted calls/transcripts/history/outbox counts),
**Latency p50/p95** per metered task stage (rolling 24 h, native
`<progress>` bars + **Table** toggle), **Cost per day** (14 UTC days from
`usage_log`, bars + **Table** toggle), and **Circuit breakers** (status
table + newest-first event log with provider, transition and age). Every
response is runtime-validated (`healthApi.ts`); malformed payloads surface
as an alert instead of crashing. Tests (`src/test/HealthPage.test.tsx`) cover
the seeded snapshot, both chart/table toggles, breaker/watchdog event logs,
polling refresh on changed data, manual refresh and initial load failure; the
Health page is in the axe baseline.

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
- Budgets page: fieldsets with legends, labelled cap inputs per scope,
  native progress elements with scope-specific aria-labels, a semantic table
  alternative toggle, `role="alert"`/`role="status"` messages.
- Calls page: labelled filter/search forms, `role="search"` region,
  table with `aria-label`, text (not color-only) feedback chips, `role=status`
  pager summary, `role="alert"` errors, masked-only transcript text.
- Providers page: labelled forms with `aria-describedby` errors, role=status
  ping results, text (not color-only) status chips, masked key `aria-label`
  context, scroll-wrapped table, keyboard reorder buttons alongside drag-drop.
- Health page: native `<progress>` charts with stage/day-specific aria-labels,
  a **Table** toggle (semantic table) next to every chart, text state chips,
  labelled event lists (`Watchdog events`, `Breaker events`), scroll-wrapped
  tables, `role="status"` poll status and `role="alert"` error region.
- axe baseline in `src/test/axe.test.tsx` (jsdom; color-contrast disabled because
  jsdom has no layout): login page, auth shell, login error state, live page
  with an active call, Providers, Modes, Calls, Budgets and Health pages —
  zero critical violations.
