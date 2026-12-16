# tpt-comms: release report

Status: the release gate passes (`scripts\check.ps1`). T13 and T14 are ticked. The browser
run passed 9/9 against a loopback harness. It did not run on a tpt-mesh address, because
this machine has none, so the mesh bind and live presence are still unverified.

## Tests
- `cargo test`: 50 passed, 0 failed. Covers every server done-when test from T3 to T12, the
  new HTTP routes (history, files, roster, heartbeat, health), backup and doctor.
- No compiler warnings from this project's code.

## Release build and audit
- `cargo build --release`: passes.
- `cargo deny check` (server): advisories, bans, licences and sources all ok.
- `cargo deny --manifest-path web/Cargo.toml --config deny.toml check licenses` (web client): ok.
- `trunk build --release` (web client): passes, output in `web/dist`.
- Remaining cargo-deny warnings are about duplicate crates from warp 0.4 and an
  unencountered licence entry. They are warnings only.

## Dependency changes (approved 2026-12-16)
- warp 0.3 to 0.4 (features: server, websocket, test). Fixes RUSTSEC-2026-0258 (h2).
- rusqlite 0.30 to 0.41 (bundled SQLite, fixes RUSTSEC-2026-0459).
- chrono replaced by time 0.3 (formatting feature). Fixes RUSTSEC-2026-0543. Time helpers are in src/clock.rs.
- tokio-tungstenite 0.20 moved to dev-dependencies (WebSocket test client only).
- No new crates in this session.

## Follow-ups (2026-12-16, second pass)
- Scheduled backup: `backup-to` with pruning, `scripts\backup-now.ps1`, `scripts\schedule-backup.ps1`.
  The task is not registered on the build machine; the wrapper was tested.
- Admin invite links: `POST /api/invites` emails the link (never shown to the admin), `POST /api/invites/accept`. Signed with HMAC-SHA256 under a server key, stored hashed, single use, 15 minutes. Mail goes through `TPT_COMMS_SMTP` (plain SMTP on the mesh) or to `data/outbox`.
- Message search: `GET /api/search` (FTS5, members' channels only, channel messages only). Index rebuilt on first open.
- Bot posts: admin creates a bot for one channel (`POST /api/bots`), bot posts with a Bearer token (`POST /api/bot/messages`), revoke with `POST /api/bots/{id}/revoke`.
- Web client: invite acceptance from the link, admin invite form, channel search.

## What this session added
- HTTP routes (src/routes.rs): message history, channel file list, file upload and
  download, presence heartbeat, channel roster with online state, health.
- Upload limit is enforced at the HTTP layer (413) and again in files::store (100 MB).
- Download sends `Content-Disposition: attachment` with a sanitised name and
  `X-Content-Type-Options: nosniff`.
- Heartbeat counts only from a mesh address that matches the session's mesh IP (spec 5A, partial).
- `tpt-comms-server backup <file>`: consistent copy with VACUUM INTO, safe while running.
- `tpt-comms-server doctor`: checks the install and changes nothing. Exits 1 on a failure.
- Web client: channel history on open, member list with online state, file list with
  download links, file upload, and a heartbeat every 10 seconds.
- `scripts\check.ps1` (full release gate) and `scripts\run.ps1` (build, doctor, seed, serve).
- README.md with quick start, settings, API, backup and restore.

## T13: browser run (done on loopback, mesh bind unverified)
- Run: headless Chrome, driven over the DevTools protocol by `browser-run/run.mjs`.
  Served by `serve_for_browser_run` (an ignored test in src/server.rs). The harness serves the
  real app on 127.0.0.1, because the shipped binary refuses that address by design.
- Result: 11/11 checks in `browser-run/results.txt`. Covered: sign-in, live channel message,
  history after reload, file upload and list, download refusal for a signed-out request,
  search, invite (the page shows a status line only; the link is read from the outbox folder,
  then the newcomer signs in), and no JavaScript errors. The screenshot is `browser-run/browser-run.png`.
- Not covered: the tpt-mesh bind (needs a 100.64.x.x address) and presence. The heartbeat
  route accepts only mesh addresses, so no one shows as online in this run.
- The client has a stylesheet (web/style.css, light and dark). Layout checked in the screenshot at 1200 px wide; the narrow layout is not screenshotted.

## Known gaps
- **Invites use an internal signature and mail, not the spec's.** tpt-identity and tpt-swarm do not
  offer the spec's contract, so tpt-comms signs (HMAC-SHA256) and sends the email itself. The relay
  path is plain SMTP with no TLS, relying on the mesh. The outbox folder holds live links: keep it
  private. Accepting an invite is not rate-limited.
- **Sign-in by email is the dev stand-in.** `TPT_COMMS_DEV_LOGIN=1` turns it on. It must be
  reviewed before any use beyond testing.
- **Search skips direct messages.** Only channel messages are indexed for search.
- **Heartbeat check is partial.** It checks the mesh address and the session's address.
  The full check against the tpt-mesh node ID waits for the tpt-mesh status endpoint.
- **Backup does not include uploaded files.** `backup` copies the database. Copy the
  `files\` folder next to it separately. README.md describes the restore steps.
- **Uploads block other requests while the file is written.** `files::store` holds the
  database lock during the disk write (up to 100 MB). Other requests wait for it. Fix:
  write the file first, then lock to record it.
- **Sessions are stored in plain text.** No hashing crate is approved. Keep the database file private.
- **Expired sessions are never deleted.** They are ignored on use. A cleanup step would be
  a small addition to `doctor` or start-up.
- **Admins are not automatically members.** An admin sees every channel in the tree but
  can post or upload only where they are a member. This may be surprising. It is a
  design choice to confirm.
- **Live-browser check of history, roster and files** is still to do (see T13).
- **tokio-tungstenite** is a dev-dependency only. Its removal would mean rewriting the
  WebSocket tests on `warp::test::ws()`, which still uses tungstenite inside warp.

## Device binding (2026-12-17, internal version of spec 5A and 5B)
- Each browser keeps a random device ID. The server stores its hash on one user. The WebSocket and heartbeat need the session cookie and the bound ID (`?node=`). Accept and dev login bind the device.
- `POST /api/users/{id}/reset-device` (admin) clears the binding and ends the user's sessions.
- Gap: the HTTP API (history, files, search) is checked by cookie and session only, not the device.
- Evidence: 67 server tests pass (1 ignored harness). Browser run 11/11 on a fresh database.

## Hardening (2026-12-17)
- The HTTP API now needs the bound device on every guarded route, not only the WebSocket and heartbeat.
- Session tokens are stored hashed. Sessions from before this change stop working.
- Invite accept and dev login are limited to 20 attempts per address per 15 minutes (429 after that).
- Evidence: 69 server tests pass (1 ignored harness). Browser run 11/11 on a fresh database.
- Still open: the mesh bind and live presence (need a tpt-mesh address on the test machine).

## Styling (2026-12-17)
- `web/style.css` (linked with a Trunk `data-trunk` tag, so it is fingerprinted into web/dist). Light and dark via the system setting. Grid layout: sidebar, messages, members, search, files. Stacks on narrow screens (below 820 px).
- Evidence: trunk build ok, browser run 11/11 on a fresh database, screenshot checked at 1200 px.
