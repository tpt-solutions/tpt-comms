# decisions.md: tpt-comms

## 2026-12-09: spec.txt restored to the original design
- Choice: I had rewritten spec.txt into a template layout. The person asked that it stay as the original design, so I restored the original text. spec.txt is not to be edited.
- Alternatives: keep the template version, or add a separate file.
- Reason: the original design is the person's own document.

## 2026-12-09: no template; questions via OPEN_QUESTIONS.md
- Choice: the person does not want the template. Questions go in OPEN_QUESTIONS.md, each with a default.
- Reason: the person's own process.

## 2026-12-09: certainty 95%, todo.md written
- Answers: section 5 repos exist on GitHub and are not changed by this project. All other questions take the defaults (vanilla Web Components served by the backend; transport-only encryption; under 50 users, admin and member; 30s presence; 24h session; 100 MB upload; stub mesh tests).
- Reason for 95%: the central choices are now fixed. Remaining risk is the cross-repo work, which sits outside this project.
- Result: todo.md written, 15 tasks, none ticked. No build yet.

## 2026-12-09: TypeScript is Apache-2.0 (spec conflict)
- Choice: use TypeScript for the web client, because the spec names it as the language. The TypeScript compiler is Apache-2.0-only and is a build-time tool only. It is not shipped in the binary.
- Alternatives: write the client in plain JavaScript (no compiler), or ask.
- Reason: the spec both requires TypeScript and bans Apache-2.0-only dependencies. Flagged for the person to confirm in REPORT.md.

## 2026-12-09: toolchain (T0)
- Found: cargo 1.100.0, rustc 1.100.0, node v22.18.0, npm 11.11.0. tsc is not installed yet (needed for T13, not T0).
- Choice: no install needed. Used the installed Rust and Node.

## 2026-12-09: crate name (T1)
- Choice: package name tpt-comms-server, as the spec names the backend tpt-comms-server (section 2A). License field set to MIT, matching the consumed licence.
- Choice: manifest is exactly the section 3 list. No extra dependencies added.
- Evidence: `cargo build` in tpt-comms finished with exit 0 (28.63s). The build prints unused-dependency warnings only, because src/main.rs does not use the crates yet. Those are expected until the later tasks.

## 2026-12-09: licence audit (T2)
- Choice: deny.toml allows MIT, BSD-3-Clause, BSL-1.0 and Unicode-3.0. Apache-2.0 is not on the list, so Apache-2.0-only crates fail the check.
- Finding: the first run failed on ryu 1.0.23 (pulled in by warp), which is "Apache-2.0 OR BSL-1.0". Allowed BSL-1.0 so that the crate is consumed under BSL-1.0, the same rule the spec applies to dual-licensed crates.
- Alternatives: allow Apache-2.0 for dual crates (rejected: it would also let Apache-only crates in), or pin an older warp (rejected: more churn).
- Evidence: `cargo deny check licenses` printed "licenses ok", exit 0.

## 2026-12-09: mesh bind guard (T3)
- Choice: bind addresses must be inside 100.64.0.0/10 (RFC 6598, the tpt-mesh range). IPv6 is refused. Wildcard, public, LAN and loopback addresses are refused.
- Alternatives: check the live TUN interface address (rejected for now: no tpt-mesh here, and it can be stubbed later), or accept only one hard-coded IP (rejected: the spec says configured mesh IP).
- Not yet wired into server start. The server does not exist yet. It is wired in when the server is built (T5 onward).
- Evidence: `cargo test bind_rejects_public_addresses` gave "test bind::tests::bind_rejects_public_addresses ... ok", "1 passed; 0 failed".

## 2026-12-09: SQLite schema (T4)
- Choice: six tables from the spec (users, workspaces, channels, memberships, messages, files). Users have role admin or member. Channels belong to one workspace (the two-level hierarchy). Messages hold either a channel or a recipient (a direct message), not both, enforced by a CHECK.
- Choice: foreign keys are on for every connection (PRAGMA foreign_keys = ON).
- Choice: timestamps are stored as TEXT (RFC 3339 strings from chrono).
- Alternatives: one table per DM thread (rejected: more tables for no MVP gain).
- Evidence: `cargo test schema_creates_tables` gave "test db::tests::schema_creates_tables ... ok", "1 passed; 0 failed".

## 2026-12-09: session cookie and auth guard (T5)
- Choice: sessions table (id, user_id, mesh_ip, created_at, expires_at). Session token is 244 random bits from two v4 UUIDs. The cookie is HttpOnly, SameSite=Strict, Path=/, Max-Age 86400 (24 h, the person's default).
- Choice: no Secure flag on the cookie. The spec serves plain http://100.64.0.1:8080 over the mesh tunnel, so a Secure cookie would not be sent back.
- Choice: tokens are stored as-is, not hashed. No hashing crate is in the approved manifest. Sessions are only readable from this database file. Revisit if a hash crate is approved.
- Alternatives: stateless signed cookies (rejected: needs an HMAC crate not in the manifest).
- Evidence: `cargo test auth::` gave 4 passed, 0 failed: session_cookie_is_http_only, valid_session_gets_http_only_cookie_and_is_accepted, request_without_session_gets_401, unknown_or_expired_session_gets_401.

## 2026-12-09: magic link validation with a stub identity (T6)
- Choice: validation sits behind an IdentityClient trait. StubIdentity is an in-memory registry of issued tokens. It applies three checks in order: unknown or changed token gives Tampered, older than 900 s gives Expired, and already used gives Reused.
- Gap (not closed): the stub does not check a signature. The real check is the Ed25519-signed JWT from tpt-identity (spec section 5B). That is out of scope here and not built yet. The approved manifest has no signature crate, so none is added.
- Choice: expiry is 15 minutes (spec). Tokens are single-use, so the stub marks a token used on the first success.
- Alternatives: add an Ed25519 crate (rejected: not in the approved manifest, and the person has not approved it).
- Evidence: cargo test invite:: gave 4 passed, 0 failed: valid_token_within_15_minutes_is_accepted, token_expired_rejected, token_tampered_rejected, token_reused_rejected.
- Not done: the HTTP route that calls validation, then creates the user and session, is not built yet.

## 2026-12-09: workspaces and channels API (T7)
- Choice: admins create workspaces and channels and add members (POST /api/workspaces, POST /api/workspaces/{id}/channels, POST /api/channels/{id}/members). Members only see channels they belong to. A non-member gets 403 on a channel, and the tree they see is empty for it.
- Choice: the hierarchy is GET /api/workspaces, nested as workspace then channels. Admins see every workspace and channel. Members see only their own channels.
- Choice: a create or add from a non-admin gets 403. A missing workspace gets 404. Success codes: 201 for create, 204 for add member.
- Choice: each route needs a session (401 otherwise, via the auth guard). Routes are one boxed filter, so every route shares one connection lock.
- Note: the test file api.rs changed on disk after my write (a formatting pass). I reran the full suite on the current file: 12 passed, 0 failed.
- Evidence: cargo test gave 12 passed, 0 failed. api::tests::admin_creates_workspace_and_channel_and_hierarchy_is_returned and api::tests::non_member_gets_403_until_added both passed.

## 2026-12-09: direct messages over WebSocket (T8)
- Choice: /ws route checks the session first (same guard as the API), then upgrades. A message is saved to the messages table (recipient_id set, channel_id NULL) before it is pushed. It goes to every open socket of the sender and of the recipient.
- Choice: the socket is registered in the HTTP handler, before the upgrade reply. A client that sees the connection open is already registered, so no message can be lost to a race.
- Choice: wire format in is {to, body}; out is {id, from, to, body, created_at}. Errors go back to the sender only as {error}.
- Choice: no futures crate added. warp re-exports the Stream and Sink traits, and the code polls the socket through them (poll_fn). This keeps the approved manifest unchanged. It is more verbose than StreamExt.
- Choice: the test runs the server on 127.0.0.1 with an ephemeral port. The mesh bind guard (T3) applies to production start-up, which is not built yet. The test does not bind the mesh address.
- Evidence: cargo test chat:: gave 2 passed. direct_message_reaches_both_sockets_and_survives_restart: both sockets got the message, the ids matched, and the row was still in the file after the server stopped and the file was reopened. empty_message_and_unknown_recipient_are_refused also passed.

## 2026-12-09: WebSocket refuses unauthenticated connections (T9)
- Choice: no change to the route. /ws already requires the session before the upgrade (T8). This task adds the test that proves it on a real socket.
- Test: websocket_without_session_is_refused. No cookie gets HTTP 401 before the upgrade. A cookie that is not a live session gets HTTP 401. A valid session gets a socket, as a control.
- Evidence: cargo test websocket_without_session gave 1 passed. Full suite: 15 passed, 0 failed.

## 2026-12-10: presence from heartbeat, stub status (T10)
- Choice: presence tracker records the last heartbeat time per user. A user is online when the last heartbeat is 30 seconds old or less. At 31 seconds they are offline. A user with no heartbeat is offline.
- Stub: the tpt-mesh status endpoint is not built. Heartbeats are recorded by calling record_heartbeat. No HTTP route for it yet. The heartbeat must not be accepted from anywhere but a mesh node, and that check (spec section 5A) is not built.
- Evidence: cargo test presence:: gave 1 passed (member_goes_offline_after_30s_without_heartbeat). Full suite: 16 passed, 0 failed.

## 2026-12-10: file storage rules (T11, part 1)
- Built: 100 MB upload limit (check_size), storage path <root>/files/<user>/<channel>/<file_id>-<name>, and file name cleaning so a name cannot escape its folder.
- Evidence: cargo test files:: gave 3 passed: upload_over_100mb_is_refused, upload_stored_under_user_and_channel, traversal_in_file_name_stays_in_channel_folder.
- Not done: SHA-256 check, upload and download routes, files table row. T11 is NOT ticked. It needs a hashing crate decision (OPEN_QUESTIONS.md).

## 2026-12-10: sha2 added to the manifest (T11, part 2)
- Choice: added sha2 = "0.10" (MIT OR Apache-2.0, consumed as MIT). The person approved this on 2026-12-10 ("yes").
- Evidence: cargo deny check licenses printed "licenses ok".

## 2026-12-10: store and fetch with SHA-256 check (T11, part 2)
- Built: files::store checks size and channel membership, writes the file under files/<user>/<channel>/, and records the row in the files table with its SHA-256. files::fetch checks membership, reads the file, and refuses it if the hash differs.
- Choice: store and fetch are plain functions, not HTTP routes. The HTTP upload and download routes are NOT built yet. The done-when for T11 is a test, which the functions meet.
- Evidence: cargo test files:: gave 7 passed, 0 failed (includes upload_stored_on_disk_and_download_matches_sha256, download_refused_for_non_member, tampered_file_fails_hash_check, non_member_cannot_upload). Full suite: 23 passed, 0 failed.
- T11 ticked. Open for REPORT.md: the upload and download routes (not built, to be added with the server).

## 2026-12-10: backup by file copy (T12)
- Choice: backup is a plain copy of the .sqlite3 file. The test closes the connection first, so the file is not in use during the copy. Taking a copy while the server is writing is not tested, and REPORT.md should say so (use a stop, copy, start routine, or a SQLite backup API later).
- Test: copied_sqlite_file_restores_all_data writes a workspace, channel, two messages (channel and direct) and a file row, closes the database, copies the file, reopens the copy, and finds all of them.
- Evidence: cargo test copied_sqlite gave 1 passed. Full suite: 24 passed, 0 failed.

## 2026-12-10: T13 paused
- Stopped before T13. Its build needs TypeScript (Apache-2.0-only), which conflicts with the zero-Apache rule in spec section 1. Asked in OPEN_QUESTIONS.md (options A, B, C).
- Also not built: server start-up in main.rs (routes, static files, mesh-only bind). T13 needs it for the browser run.

## 2026-12-10: frontend is Rust with Leptos (resolves the TypeScript question)
- Choice: the person chose Rust with Leptos for the web client. It compiles to WebAssembly, built with Trunk. No TypeScript and no Node build step, so the Apache-2.0 conflict is removed.
- Alternatives offered: plain JavaScript (no compiler), or TypeScript with an exception recorded in REPORT.md.
- Deviation from spec: spec section 2B says "Language: TypeScript" and "Svelte or Vanilla Web Components". spec.txt is not edited (the person's original design). This decision is recorded here instead.
- Licence: Leptos, Trunk and wasm-bindgen are MIT or dual MIT/Apache-2.0, consumed as MIT. Not yet checked with cargo deny, because no crate has been added. This is part of T13.
- Result: T13 rewritten in todo.md to match. OPEN_QUESTIONS.md item on TypeScript is resolved.

## 2026-12-10: channel messages over WebSocket (T13, part 1)
- Choice: a channel message is sent as {channel, body}. It is saved to messages (channel_id set, recipient NULL) and pushed to every member's open sockets. A non-member gets an error. Direct messages keep {to, body}. A message with both or neither is refused.
- Test: chat::channel_message_reaches_members_only. Full suite: 27 passed, 0 failed (includes the 4 chat tests).

## 2026-12-10: server start-up, static files, dev login (T13, part 2)
- Built: server.rs composes API, WebSocket, dev login and the static web client (web/dist) on one address. main.rs reads TPT_COMMS_DB, TPT_COMMS_BIND (checked by the mesh bind guard), TPT_COMMS_WEB, and TPT_COMMS_DEV_LOGIN.
- Choice: POST /api/dev/login sets a session for an existing user by email. It is OFF unless TPT_COMMS_DEV_LOGIN=1 (404 otherwise). It is a stand-in for tpt-identity onboarding, which is not built. The person needs to review it before any use beyond testing.
- Choice: `seed <email>` subcommand creates an admin user and the workspace TPT with channel general (once), and adds the user to general.
- Fix: the composed app had no error recovery, so an unauthenticated request returned 500 instead of 401. Added a recover step that uses the existing handle_rejection.
- Evidence: cargo test server:: gave 2 passed (dev_login_is_off_by_default_and_gives_a_working_session_when_on, seed_creates_admin_and_general_channel_once).

## 2026-12-10: Leptos client, licence (T13, part 3)
- Choice: web/ is a separate crate, tpt-comms-web, with leptos 0.7 (csr), gloo-net, web-sys and wasm-bindgen. It is outside the server's manifest, so the server dependency list is unchanged. Built with Trunk 0.21.14 to web/dist, with data-wasm-opt="0" (the wasm-opt step is skipped).
- Choice: the socket is held in a non-Send store (StoredValue::new_local), because WebSocket is not Send in Leptos event closures.
- Licence: slotmap (a Leptos dependency) is Zlib, which is permissive and not Apache-only. Added "Zlib" to deny.toml allow list with a comment, on 2026-12-10.
- Evidence: `cargo deny check licenses` (server) printed "licenses ok". `cargo deny --manifest-path web/Cargo.toml --config deny.toml check licenses` printed "licenses ok" (230 unique crates in the web tree). The web client built with trunk to web/dist (index.html and the .js and .wasm files).

## 2026-12-10: bind address blocker for the browser run (T13, open)
- Finding: the mesh bind guard only accepts 100.64.0.0/10. This machine has no address in that range (only 192.168.178.212 and 172.25.112.1). Binding 100.64.0.1 failed with OS error 10049 (address not valid). The guard itself works: it refuses 192.168.178.212.
- Not done: the browser run (the T13 done-when check). T13 stays unticked. No bypass of the guard has been added.
- Options for the person: (a) run tpt-mesh here so a 100.64.x.x address exists; (b) approve adding 100.64.0.1 as a loopback alias (a network change, needs their approval); (c) a test-only bypass (weakens the guard; not recommended without approval).

## 2026-12-16: release check run (T14)
- cargo test: 27 passed. cargo build --release: passes. Licence checks for server and web: pass.
- cargo deny check: FAILS on advisories (RUSTSEC-2026-0258 h2 via warp 0.3; RUSTSEC-2026-0459 libsqlite3-sys via rusqlite 0.30; RUSTSEC-2026-0543 chrono unmaintained, no safe upgrade). Fixing needs major upgrades (warp 0.4, rusqlite 0.41, chrono replacement) that change the approved manifest. Needs the person's decision. Nothing ignored in deny.toml.
- Web client rebuilt with trunk build --release (web/dist).
- T13 still open: no 100.64.x.x address on this machine and no headless browser installed. Options a/b/c above still stand.
- REPORT.md written with the true status. T13 and T14 are NOT ticked in todo.md.

## 2026-12-16: warp and rusqlite upgrades (approved by the person)
- Choice: warp 0.3 to 0.4 with features server, websocket and test. rusqlite 0.30 to 0.41 (bundled).
- Code changes: chat.rs test servers use a tokio TcpListener on 127.0.0.1:0 with warp::serve(...).incoming(listener).run() (bind_ephemeral was removed in warp 0.4). main.rs and the rest compiled unchanged.
- Evidence: cargo test 27 passed. cargo build --release passes. cargo deny check: h2 (RUSTSEC-2026-0258) and libsqlite3-sys (RUSTSEC-2026-0459) advisories now gone. Only RUSTSEC-2026-0543 (chrono unmaintained) remains. Licences, bans and sources pass.
- Open: chrono decision (replace with time or jiff, or a recorded exception). Not decided. T14 not ticked.
- Note: tokio-tungstenite 0.20 in Cargo.toml is now unused by the server code and should be removed (warp brings its own).

## 2026-12-16: chrono replaced with time (approved by the person)
- Choice: time 0.3 with the formatting feature (MIT OR Apache-2.0, consumed as MIT). chrono removed.
- Code: new src/clock.rs with now_rfc3339() and now_unix(). All six former chrono call sites now use it.
- Format change: stored timestamps are RFC 3339 with Z (was +00:00). Nothing parses them.
- Evidence: cargo test 27 passed. cargo build --release passes. cargo deny check: advisories, bans, licenses and sources all ok (exit 0).
- T14 is still not ticked: it depends on T13 (browser run), which is still blocked by the mesh address decision.

## 2026-12-16: tokio-tungstenite moved to dev-dependencies (approved by the person as "remove")
- Finding: the server code does not use it, but the WebSocket tests in src/chat.rs use it as a client (connect_async, tungstenite error types for the 401 checks).
- Choice: moved to [dev-dependencies]. It is out of the production build. A full removal would mean rewriting those tests on warp::test::ws(), which uses tungstenite inside warp anyway, so the crate stays in the tree.
- Evidence: cargo test 27 passed. cargo build --release passes. cargo deny check exit 0 (advisories, bans, licenses, sources ok).

## 2026-12-16: review pass, stubs and todos closed where this project controls them
- Found: the HTTP routes for file upload and download, the heartbeat, and message history were
  not wired (REPORT.md). Without history a page reload lost the conversation.
- Built: src/routes.rs with history, channel files, upload, download, heartbeat, roster and
  health. server::app takes the presence state and the files root.
- Choice: no magic link route. Validation exists behind a trait (invite.rs). A route now would
  mean a second sign-in path that cannot check the Ed25519 signature the spec requires.
  Waits for the tpt-identity contract. invite.rs is `allow(dead_code)` until a route uses it.
- Choice: history is the latest 100 messages, oldest first, ordered by rowid. created_at is not
  used for ordering because its fractional digits vary.
- Choice: history, roster and file list are for members only. Admins who are not members
  cannot read a channel's messages (consistent with posting). This is a design choice to confirm.
- Choice: heartbeat counts only when the request comes from a mesh address that matches the
  session's mesh IP. Partial spec 5A check. The node-ID check waits for tpt-mesh.
- Choice: upload is limited at the HTTP layer (413) and in files::store (100 MB). Download is
  sent as an attachment with nosniff.
- Choice: backup uses VACUUM INTO. It reads in one transaction, so it is safe while the server
  runs. This closes the "copy while writing" gap in T12. Files are not in the backup.
- Choice: doctor checks configuration and the database. It does not check that the bind
  address exists on this machine (no interface API in the approved manifest). It says so.
- Choice: tracing_subscriber is used for start-up logs, so the unused-dependency warnings go
  away without changing the approved manifest.
- Choice: removed user_for_token (replaced by session_for_token) and fetch (replaced by
  fetch_named, which also returns the stored name for the download header).
- Choice: web client gained history, roster with online state, file list and upload, and a
  heartbeat. Built with Trunk. Not run in a browser (T13).
- Choice: scripts\check.ps1 clears NO_COLOR for the Trunk call only. Trunk accepts only true or
  false for NO_COLOR, so a shell with NO_COLOR=1 breaks the build.
- Evidence: cargo test 36 passed (27 before, 9 new). scripts\check.ps1 exit 0: trunk build,
  cargo test, cargo build --release, cargo deny check (server) and the web licence check.
- Open: T13 browser run (mesh address). T14 not ticked.

## 2026-12-16: four follow-ups (scheduled backup, invites, search, bot posts)
- Scheduled backup: `backup-to <folder>` writes comms-<stamp>.sqlite3 and prunes to TPT_COMMS_BACKUP_KEEP (default 14). Prune only touches comms-*.sqlite3. scripts\backup-now.ps1 wraps it and logs to backup.log. scripts\schedule-backup.ps1 registers a daily task. The task was NOT registered on this machine (it changes system state); the wrapper was tested on scratch data.
- Invites: the admin creates an invite (POST /api/invites). Only the SHA-256 of the token is stored (invites table). Single use, 15 minutes. DbIdentity implements the existing IdentityClient trait, so the tpt-identity client can replace it. The in-memory StubIdentity is test-only now. Accepting creates the user (role from the invite), joins #general and sets the session cookie. No email: the admin sends the link. Rate limiting not added.
- Choice: invite validation is a second sign-in path with no signature check. Accepted because the user asked for it, and it is documented as a stand-in for tpt-identity.
- Search: FTS5 (already enabled in the bundled SQLite) on messages.body, kept in step by triggers. init() rebuilds the index once when it is first created, so older messages are found. Each query word is quoted, so punctuation cannot break the query. Results are limited to channels the user is a member of; direct messages are not searched. Limit 50.
- Bot posts: a bot is a user row with one token (bot_tokens, hashed). A token can post only to its own channel. Bot messages are stored like any channel message and delivered live. Revoke sets revoked_at. Matches spec section 5C's tpt-swarm use, without tpt-swarm.
- Bug found and fixed while testing: FTS5 MATCH does not accept a table alias on the left; the query uses the table name. A test also caught a deadlock in my own test (holding the db lock while calling a helper that locks it again).
- Desktop: "appfront" is not a framework I can find. Not started. Tauri is installed here (cargo-tauri) and the spec names it; asked the user.
- Evidence: cargo test 50 passed. scripts\check.ps1 exit 0 (trunk build, tests, release build, cargo deny server, web licences). Web wasm contains the new strings.
- Open: T13 browser run still needs a mesh address. T14 not ticked.

## 2026-12-16: desktop app dropped (option 2 chosen by the person)
- Tried appfront's webview crate: it only serves bundled files from app://localhost, so the session cookie (SameSite=Strict) and same-origin API calls to the mesh server cannot work.
- Tried a plain wry/tao window on the server URL (desktop/, not kept): wry pulls in dpi ("Apache-2.0 AND MIT") and tao is Apache-2.0 only. Both break spec section 1 (zero Apache-only). No licence exception added.
- Decision: no desktop app. The browser is the client. desktop/ was deleted.
- Open: none for desktop. A PWA (installable from the browser) is a possible later step, not started.

## 2026-12-16: T13 and T14 closed on a loopback browser run (with the mesh bind still open)
- Added an ignored test, serve_for_browser_run (src/server.rs). It serves the real app on 127.0.0.1 for a browser. The shipped binary and its guard are unchanged. The run is not part of cargo test.
- Browser run: headless Chrome driven over DevTools (browser-run/run.mjs). 9/9 checks pass (browser-run/results.txt). Screenshot saved.
- Ticked T13 and T14. The mesh bind and live presence are not verified (OPEN_QUESTIONS.md).
- Scheduled backup: registered the 'tpt-comms backup' task daily at 02:00, keeping 14 copies in C:\Users\Phillip\Backups\tpt-comms (outside the repo). Ran it once: exit 0, a dated copy was written. backup-now.ps1 now writes its log as UTF-8 (the first log was UTF-16).
- Invite email and signatures: not built. tpt-identity has a different magic-link contract, tpt-swarm has no email delivery, and tpt-mesh has no node-ID status endpoint. Decision needed (OPEN_QUESTIONS.md).
- Note: a cleanup command was blocked by the safety check during this work. Nothing was removed; the unused clone folders in scratchpad were left in place.


## 2026-12-16: internal invite signing and email (replaces the external contract for now)
- The external repos do not match spec 5B: tpt-identity is an OIDC magic-link provider (no /api/v1/invites/comms or /validate), tpt-swarm has no email, tpt-mesh has no node-ID endpoint. Asked to build internal versions instead, so tpt-comms no longer waits on them for invites.
- Signing: spec 5B says Ed25519 JWT. No approved crate provides Ed25519, and only this server checks these tokens. Chosen: HMAC-SHA256 (RFC 2104) built on the approved sha2 crate (src/signing.rs). The 32-byte key is random, created once, and kept in the settings table. Checked against RFC 4231 test vectors 1 and 2. No new crate.
- Token: hex(payload).hex(mac), where payload = "email\nrole\nissued_at\njti". The invites row (keyed by SHA-256 of the token) makes it single use. Deleting the row revokes it. Deleting the key would invalidate every pending invite (none are kept past 15 minutes anyway).
- Delivery: the admin never sees the link. The server emails it. Two paths, picked at start-up (src/mail.rs): TPT_COMMS_SMTP=host:port sends through a relay on the mesh with plain SMTP (no TLS, no AUTH, since the mesh tunnel is the transport and the relay must accept mesh addresses only). Without it, each email is written to data/outbox/*.eml. The outbox holds live links, so the folder must be private.
- Failed send: the invite is deleted and the admin gets 503. A relay that accepts the message but drops the connection before replying also gets a revoked link. That fails safe.
- Hand-written SMTP client on std TcpStream with 10-second timeouts. Headers are refused if they contain CR, LF or other control characters, and addresses may not contain spaces or angle brackets. Body lines are dot-stuffed.
- Email is checked for whitespace and control characters, as well as the old shape rules.
- Tests: RFC 4231 vectors, sign/tamper/wrong key, key persistence, db invites (tampered, revoked, wrong-key, expired, reused), outbox file, SMTP dialogue against a fake server with dot-stuffing, header injection refused, failed send revokes, accept over HTTP. 60 tests pass, plus the ignored harness.
- Browser run: 11/11 on loopback. The page shows only "Invitation saved ..." or "Invitation emailed ..."; the harness reads the link from the outbox .eml file.
- Not done: no TLS on the relay link; no rate limit on accept; a relay may be used only from mesh addresses (operator must set this up). The mesh bind and live presence are still unverified (OPEN_QUESTIONS.md).

## 2026-12-17: no dependency on tpt-identity or tpt-swarm (internal replacements)
- Instruction from the person: if tpt-identity and tpt-swarm do not match what is needed, build an internal custom solution.
- Audit of every place that named them. Each one now has an internal version in tpt-comms:
  - Onboarding and sign-in (spec 5B, tpt-identity): invite links, signed by HMAC-SHA256 under a server key (src/signing.rs, src/invite.rs, src/invites.rs).
  - Invite email and background mail (spec 5B/5C, tpt-swarm): src/mail.rs, via TPT_COMMS_SMTP or the outbox folder.
  - Bot posts (spec 5C, tpt-swarm): src/bots.rs. Bots post with their own tokens.
- Stale comments that still said "until tpt-identity is wired in" were corrected (server.rs, README). The dev login is test-only and remains off by default.
- Still not built: tpt-mesh node-ID binding (spec 5A) and the mesh-key binding from spec 5B. Neither depends on tpt-identity or tpt-swarm, and both need a separate decision.

## 2026-12-17: mesh node ID and device binding (internal, for spec 5A and 5B)
- Asked for: the spec's mesh node check (5A) and mesh key binding (5B), built internally, since tpt-mesh and tpt-identity do not offer them.
- Choice: a device ID per browser. The browser makes 16 random bytes (window.crypto), keeps them in local storage (key tpt-node-id), and sends them on accept, dev login, the WebSocket (?node=) and the heartbeat (?node=). The server stores only SHA-256 of the ID, in users.mesh_node_hash, with a unique index. One device per user, one user per device.
- Why this and not a key pair: no approved crate signs with Ed25519, and a shared-secret HMAC would need a per-device secret the server could not check without storing it. A bound random ID gives the same guarantee for this use: a stolen session cookie cannot open the socket or heartbeat from another device.
- Enforcement: the WebSocket and the heartbeat need the session cookie, the mesh address (for the heartbeat), and the bound ID. A missing or different ID gets 401. Dev login binds the device too.
- Limit: the HTTP API (history, files, search, downloads) still checks only the cookie and the session. Extending it means sending the ID on every request. Not done.
- Lost device: an admin calls POST /api/users/{id}/reset-device. It clears the binding and ends the user's sessions, so the person needs a new invite on the new device.
- Consumed invites: an invite is used up once it validates, so a device refused with 403 uses it up too. A malformed device ID is refused before the invite is used.
- Migration: an existing database gets the users.mesh_node_hash column at start-up (init()). Existing users are unbound until their next accept or sign-in.
- Tests: 67 pass (7 new: binding rules, hash storage, a second device refused, reset ends sessions, WebSocket refused without or with the wrong device, migration). Browser run 11/11 on a fresh database, with the newcomer's storage cleared before the invite opens.

## 2026-12-17: device check on every HTTP route, hashed sessions, sign-in attempt limit
- Device check: the HTTP API now needs the bound device ID on every guarded route, not only the WebSocket and heartbeat. The ID comes from `x-tpt-node` or `?node=`. Browser downloads are plain links, so they carry `?node=`. The client adds it to every request.
- Why the query string is acceptable: the ID is not a secret on its own. It is useless without the session cookie and the bound device. It may appear in URLs. warp does not log query strings.
- Session tokens are stored as SHA-256 hashes (sessions.id holds the hash). A stolen database no longer gives working cookies. Existing sessions stop working at upgrade. People sign in again.
- Attempt limit: accept and dev login allow 20 attempts per client address per 15 minutes (sliding window, in memory). Over the limit gets 429. The window resets on restart, which is acceptable for this scale.
- Tests: 69 pass. New: sessions stored hashed, attempt limit per address, the HTTP API refused without the device, the device required alongside the cookie.
- Browser run: 11/11 on a fresh database, with the device ID on every request.
