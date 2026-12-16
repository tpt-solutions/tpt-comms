# tpt-comms todo

Source: spec.txt (original design, unchanged). Answers recorded in OPEN_QUESTIONS.md.
Scope: this project writes only inside tpt-comms. Nothing here depends on tpt-identity or tpt-swarm: invites, invite signing, invite email and bot posts are built inside tpt-comms (decisions.md, 2026-12-17). tpt-mesh's node-ID endpoint (spec 5A) is still not used.

- [x] T0. Check the toolchain
  - Depends on: none
  - Done when: `cargo --version` and `node --version` both print a version (install Rust or Node if missing, and record it in decisions.md)

- [x] T1. Rust crate skeleton with the approved manifest
  - Depends on: T0
  - Done when: `cargo build` succeeds in tpt-comms, with the spec section 3 dependencies (plus any added under decisions.md)

- [x] T2. Licence audit config
  - Depends on: T1
  - Done when: a committed deny.toml exists and `cargo deny check licenses` passes with its output shown

- [x] T3. Mesh-only bind guard
  - Depends on: T1
  - Done when: test `bind_rejects_public_addresses` passes (0.0.0.0 and public IPs refused, configured mesh IP accepted)

- [x] T4. SQLite schema and storage layer
  - Depends on: T1
  - Done when: test `schema_creates_tables` passes (users, workspaces, channels, memberships, messages, files)

- [x] T5. Session cookie and auth guard
  - Depends on: T4
  - Done when: tests show a valid session gets HttpOnly cookie, and a request without it gets 401

- [x] T6. Magic link token validation (stub tpt-identity)
  - Depends on: T5
  - Done when: tests `token_expired_rejected`, `token_tampered_rejected`, `token_reused_rejected` pass; expiry is 15 minutes

- [x] T7. Workspaces and channels API with membership checks
  - Depends on: T5
  - Done when: test shows admin creates workspace and channel, hierarchy is returned, and a non-member gets 403

- [x] T8. Direct messages over WebSocket, persisted
  - Depends on: T7
  - Done when: test shows a DM from A to B reaches both sockets in real time and is still present after a restart

- [x] T9. WebSocket refuses unauthenticated connections
  - Depends on: T8
  - Done when: test shows a WebSocket upgrade without a valid session cookie is refused

- [x] T10. Presence from mesh heartbeat (stub status endpoint)
  - Depends on: T8
  - Done when: test shows a member goes offline after 30 seconds with no heartbeat

- [x] T11. File upload and download
  - Depends on: T7
  - Done when: test shows upload stored at files/<user_id>/<channel_id>/, download SHA-256 matches, and a file over 100 MB is refused

- [x] T12. Backup by file copy
  - Depends on: T8, T11
  - Done when: test shows a copied .sqlite3 file, opened by a new server, restores workspaces, channels, messages and file metadata

- [x] T13. Web client served by the backend (Rust, Leptos, per the person's choice 2026-12-10)
  - Depends on: T9, T11
  - Done when: a Leptos client crate (tpt-comms-web, compiled to WebAssembly) builds with Trunk, its static output is served by the backend, and a browser run sends and receives a channel message (screenshot or recorded output saved in the project)

- [x] T14. Release check
  - Depends on: T2, T12, T13
  - Done when: `cargo build --release` succeeds, `cargo deny check` passes, and REPORT.md is written

Status 2026-12-17: stylesheet added. Device binding on every HTTP route and WebSocket, hashed sessions, attempt limit; 69 tests pass. Status 2026-12-16: T13 and T14 ticked. The browser run passed 11/11 on a loopback harness (browser-run/results.txt, screenshot in browser-run/). Invite email and signatures are built internally (decisions.md, 2026-12-16 entry). It did not use a tpt-mesh bind, which this machine cannot provide, so the mesh bind and live presence remain unverified (OPEN_QUESTIONS.md).
