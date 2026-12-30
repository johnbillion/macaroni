This is a Tauri and Preact app that displays an inbox for a HackerOne bug bounty program.

## Linting, formatting, and tests

After you've completed a task, such as fixing a bug or building a new feature, run the linting and testing and fix any issues that are reported.

**Frontend** — run from the repo root:

- `npm run check` — Biome lint, applies fixes in place
- `npm run lint` — Biome lint only, no writes.
- `npm run format` — Biome format, applies fixes in place
- `npx tsc --noEmit` — Type check

**Rust** — run from the `src-tauri` directory:

- `cargo fmt` — Rust format, applies fixes in place
- `cargo clippy --all-targets --fix` — Rust lint, applies fixes in place
- `cargo test` — Unit tests

## Building and signing

`npm run build` signs the bundle with the Developer ID identity named in `src-tauri/tauri.conf.json`. A stable signature is what lets the keychain's "Always Allow" stick, so a signed build reads the credentials without prompting. If that identity isn't in your keychain, override it for the build with `APPLE_SIGNING_IDENTITY="-"` to sign ad hoc; the keychain will then prompt on every rebuild.

The build script exports a gitignored `.env` from the repo root before running Tauri. Notarisation happens during the build when it holds Apple ID credentials, and is skipped with a warning otherwise:

```sh
APPLE_ID=you@example.com
APPLE_PASSWORD=xxxx-xxxx-xxxx-xxxx   # an app-specific password, not the account password
APPLE_TEAM_ID=BULJM2WQ7M
```

A notarised build opens straight from a GitHub download; an unnotarised one has to be allowed under System Settings → Privacy & Security first.

Launch is gated behind Touch ID via LocalAuthentication (`src-tauri/src/unlock.rs`). This is a gate on the app, not on the keychain item: binding the item itself to Touch ID needs the data-protection keychain, whose `keychain-access-groups` entitlement is restricted and needs a Developer ID provisioning profile embedded in the bundle. A binary that claims the entitlement without one is killed at launch.

## HackerOne API

The app calls the [HackerOne v1 API](https://api.hackerone.com/customer-resources/) from the Rust side using HTTP Basic auth (API username + token, entered via Settings, stored in the OS keychain). Base URL: `https://api.hackerone.com/v1`.

All API access is wrapped behind the `HackerOneApi` trait in `src-tauri/src/hackerone.rs`. The frontend never talks to HackerOne directly — only through Tauri commands in `src-tauri/src/commands.rs`, surfaced to the UI via `src/api/client.ts`.

The app is **read-only** against HackerOne: every trait method funnels through the single `get_json` helper, which only issues HTTP `GET` requests. Nothing is created, edited, or deleted on HackerOne. If you add a write (`POST`/`PUT`/`PATCH`/`DELETE`), you're breaking that invariant — update this note and the README accordingly.

### Local database is the primary source

The app is driven primarily by a local SQLite database (`<app_data_dir>/macaroni.db`), not live HackerOne API calls. The database is encrypted at rest with SQLCipher.

To inspect the database during development, use the `sqlcipher` CLI (`brew install sqlcipher`) and key it from the keychain:

```sh
sqlcipher "$HOME/Library/Application Support/com.johnbillion.macaroni/macaroni.db" \
  "PRAGMA key = \"x'$(security find-generic-password -s com.johnbillion.macaroni -a default -w | jq -r .db_key)'\";" \
  "SELECT count(*) FROM reports;"
```

The frontend lists reports **only** via the `query_reports` command, which runs filters/search as SQL against this mirror and returns every match (no pagination). Keyword search is a plain case-insensitive `LIKE` substring match over the title and description (fast enough as a scan at this scale — no full-text index to maintain). The background sync engine (`src-tauri/src/sync.rs`, kicked off by `start_report_sync`) is the only thing that calls the `/reports` list endpoint: on launch it fetches the first page of open reports, catches up on anything updated since the watermark (sorted by `-reports.last_activity_at`), backfills all reports oldest-first (`page[size]=100`, HackerOne's max), and hydrates each report's full detail with bounded concurrency. It reports progress via the `sync:status` (Topbar indicator) and `sync:changed` (re-query trigger) events. `get_report` still fetches a single report live (for the selected-report poll) and writes the result through to the DB.

The discussion view (the second tab in the top bar) is a second read of the same mirror: `query_discussion` (`recent_discussion`) joins `json_each(detail_json, '$.activities')` against the reports table, keeps the `comment` activities, every `bug-*` state change (new, needs more info, triage, reopen, closure for any reason, …) plus the event kinds in `DISCUSSION_EVENT_KINDS` (lock, mediation request, code review request, bounty suggested/awarded/ineligible, disclosure request, disclosure), and returns the newest 100 across every report in every state. A radio group picks what to hide: nothing, the triage bot (the username set in Settings, an option only once one is set), or the program team plus the triage bot. The frontend passes the team member ids (see below) and a `hide_triage_bot` flag, the command reads the bot's username from settings, and the query drops that activity before the limit applies. Each row carries the whole `Activity`, so the frontend phrases events with the same `describeEvent`/pill code as the report's activity log. It stores and fetches nothing of its own — a report shows up in it once its detail has synced, and hackbot's pre-submission trigger comments are filtered out to match what the detail pane hides. Every sidebar facet filters the inbox query, so the sidebar is hidden along with the inbox table. While the view is open the frontend holds off the sync and the inbox re-query, but not the selected-report poll — a bulk selection holds both (`listRefreshHeld` vs `detailRefreshHeld` in `App.tsx`). Because only the selected report is polled, every other report's in-state detail drifts behind the mirror; clicking a comment the held snapshot predates re-reads that report's detail from the mirror so the thread has the comment to scroll to.

Who counts as program team is decided by user id, against every id ever recorded in the `team_members` table, not just the live member list. HackerOne drops a user from `GET /programs/{id}/members` when they leave or their API key is deleted, and a deleted API user is also renamed and loses its `user_type`, but its past activity keeps the same actor id. Each `list_program_members` call records the live member ids plus any actor seen in the mirror with `user_type: "api"` (organisation API users are always program-side), and returns both the live list (for the assignee filter) and every recorded id (for the team checks in the activity log and the discussion view).

The triage bot is recognised in a similar way. Settings holds its username, and the `triage_bot_accounts` table holds every user id seen acting under that username, so its old comments still count after its API key is replaced and the old account is renamed. `record_triage_bot_accounts` fills the table at launch, at the start of each sync, and when the setting changes. The inbox's triage bot column and the discussion view match on either the current username or a recorded id. Wiping the database loses the recorded ids, and an account that has already been renamed can't be linked to the username again.

A report's asset and inboxes are each stored once, in the `assets` and `inboxes` tables keyed on their HackerOne ids. The report's `summary_json` holds only `asset_id` and `inbox_ids`, and reads join the names back in, so a renamed asset or inbox shows its new name on every report as soon as any one of them is re-fetched.

Image attachments get their pixel size the same way. HackerOne's attachment record carries no dimensions, so after a report's detail is stored (by the sync backfill or `get_report`) `attachments::probe_images` fetches the first 256 KB of each not-yet-probed `image/*` attachment from its presigned URL and reads the size out of the file header with the `imagesize` crate. The result lives in the `attachment_dimensions` table keyed on the attachment id, never in `detail_json`; `get_detail`, `recent_discussion`, and `get_report` join it back onto each `Attachment` as `dimensions`. A probe that gets a definitive non-answer (a 4xx, or bytes that aren't an image, which happens because the API's `content_type` is unreliable) stores a row with NULL width and height so the attachment is never fetched again; a transport error stores nothing and the next sync retries. The frontend puts the size on the `<img>` as `width`/`height` plus an inline width scaled to the CSS limits, so the box is reserved before the image loads.

Inbox filtering is the one facet not backed by a generated column: a report carries a *list* of inbox ids (`$.inbox_ids` in `summary_json`), so `query` matches it with an `EXISTS (SELECT 1 FROM json_each(summary_json, '$.inbox_ids') WHERE value IN (…))` subquery over the selected inbox ids. The sidebar's inbox options come from `list_inboxes` (`distinct_inboxes`), which joins the same `json_each` expansion across all of a program's synced reports against the `inboxes` table. HackerOne exposes no endpoint to enumerate or filter reports by inbox, so both the option list and the filter are derived and applied locally. The sidebar's asset options (`distinct_assets`) and the asset filter work on the asset id in the same way.

Two behaviours to know about: local keyword search (`LIKE` over title + description) does **not** exactly match the API's opaque `filter[keyword]`; and because the DB can filter locally, the sidebar's `unrated` severity facet (null `severity_rating`) now actually works, unlike against the API.

### Querying the HackerOne API manually

The API credentials live in the same keychain item as the database key, under `.credentials`. To call the API from the shell:

```sh
CREDS="$(security find-generic-password -s com.johnbillion.macaroni -a default -w | jq -r '.credentials | "\(.username):\(.token)"')"
curl -s -u "$CREDS" -H 'Accept: application/json' 'https://api.hackerone.com/v1/reports/2793672' | jq .
```

API users are renamed to `api_<random>` when their key is deleted, but keep their user id.

Program-scoped endpoints take the program's numeric id, not its handle (`/programs/wordpress/...` returns `null` data). Look it up with `GET /me/programs`; the WordPress program is `55`.

When the official docs are ambiguous or contradicted by 4xx responses, cross-reference working third-party clients:

- [nu11pointer/hackerone-cli](https://github.com/nu11pointer/hackerone-cli) — Go CLI; good for exact endpoint paths and request bodies.
- [github/hackerone-client](https://github.com/github/hackerone-client) — Ruby wrapper; solid on reports, comments, state changes, and assignees (doesn't cover inboxes).

## Triage sites

The triage commands live in `src-tauri/src/triage.rs`. `run_triage` gives each run its own WordPress Playground site (`src-tauri/src/playground.rs`). Playground isn't bundled. On first use, `npm install --ignore-scripts` puts the `@wp-playground/cli` version pinned in `CLI_VERSION` into `<app_data_dir>/playground`, and WP-CLI is downloaded next to it and checked against `WP_CLI_SHA256`. To upgrade either one, bump the constant (and the checksum) and try a triage run. The CLI runs with `HOME` set to `<app_data_dir>/playground/home`, so its download cache stays in the app's data folder too.

WordPress versions need no app change. `--wp=latest` asks wordpress.org on every boot. Playground caches `--wp=trunk` under a fixed name and never fetches it again, so trunk is passed as the nightly zip URL with the day number in the query string, which Playground caches per URL. Stale nightly zips are pruned after two days.

A run wipes and recreates `<app_data_dir>/playground/sites/<report_id>`, boots `wp-playground-cli server` with `wordpress/` mounted at `/wordpress`, and waits for its `Ready!` line. Then it writes a mail-capture mu-plugin and two scripts, and spawns `claude` in that directory with a generated environment section ahead of the prompt. `./wp` runs WP-CLI through the CLI's `php` command against the same files and SQLite database. It's a separate PHP process, so the server and WP-CLI each see the other's writes. `./serve` restarts the site in place for a resumed session. The server is killed when the run ends (`kill_on_drop`), and sites are pruned a week after their last run.

## Important principles

| Principle | Approach |
|---|---|
| **Declarative** | Preact components as pure functions of props and state |
| **Polymorphic** | TypeScript discriminated unions + render maps for revision types, content types, etc. |
| **Reactive** | `useState` / `useContext` with lifted state; `useReducer` for centralized transitions |
| **State-driven** | Single global store via Context + `useReducer`; UI is a projection of state |
| **Testable** | Trait-based Rust services with mock implementations; transport-layer mocking on the frontend |
| **Pure views** | No side effects in components; actions dispatched via context callbacks |
| **Minimal frontend logic** | The frontend renders and captures user intent; business logic lives in Rust |
| **Semantic** | Front end markup and styling should use modern, semantic HTML and built-in functionality where possible |
| **Accessible** | Front end should use accessible controls, be keyboard accessible, and be WCAG AA compliant |
| **One source of truth** | All data and all fields appear in the database exactly once, no duplication of data between fields or tables |
