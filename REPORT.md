# tpt-comms: release report

Status: the release checks pass. T13 (browser run) is still open, and T14 depends on it, so T14 is not ticked.

## Tests
- `cargo test`: 27 passed, 0 failed (all server tests, including the T3 to T12 done-when tests).

## Release build
- `cargo build --release`: PASSES (2 warnings about unused manifest entries, to be tidied).

## Dependency changes (approved 2026-12-16)
- warp 0.3 to 0.4 (features: server, websocket, test). Fixes RUSTSEC-2026-0258 (h2).
- rusqlite 0.30 to 0.41 (bundled SQLite that fixes RUSTSEC-2026-0459).
- chrono replaced by time 0.3 (formatting feature). Fixes RUSTSEC-2026-0543 (chrono unmaintained). Time helpers are in src/clock.rs.

## Licence and security audit
- `cargo deny check`: advisories ok, bans ok, licenses ok, sources ok (exit 0).
- Web client: `cargo deny --manifest-path web/Cargo.toml --config deny.toml check licenses`: licenses ok.
- Duplicate-crate warnings (getrandom, http, rand, syn, tungstenite and others) come from warp 0.4 and are warnings only.
- Stored timestamps are now RFC 3339 with a Z suffix (time crate) instead of chrono's +00:00 suffix. No code parses them, so existing rows stay valid text.

## T13: browser run (open)
- The Leptos web client (web/, tpt-comms-web) builds with Trunk to web/dist.
- The browser run needs the server bound to a tpt-mesh address (100.64.0.0/10). This machine has none. The mesh bind guard refuses other addresses by design. No headless browser binary was found here.
- Options: run tpt-mesh on this machine; approve adding 100.64.0.1 as a loopback alias; or a test-only bypass (not recommended).

## Known gaps
- tokio-tungstenite 0.20 is now a dev-dependency only (WebSocket test client). It is not in the production build. Full removal would mean rewriting the WebSocket tests on warp::test::ws(), which still uses tungstenite inside warp.
- HTTP upload and download routes are not built (functions exist and are tested).
- Mesh heartbeat route and the spec 5A mesh-only check on heartbeats are not built (stub only).
- Dev login (TPT_COMMS_DEV_LOGIN=1) is a stand-in for tpt-identity and must be reviewed before any non-test use.
- Backup by file copy is only tested with the database closed. Copying while the server writes is not tested.
