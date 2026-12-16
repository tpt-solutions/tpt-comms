# tpt-comms: open questions (answered)

Certainty: **95%**. Build gate met. todo.md has been written.

1. Other repos: tpt-mesh, tpt-identity and tpt-swarm exist on GitHub. Their section 5 changes are not made by this project. tpt-comms is tested against stubs.
2. Frontend: vanilla Web Components with TypeScript, served by the backend (default).
3. Encryption: tunnel encryption only for the MVP (default).
4. Users: under 50, admin and member roles (default).
5. Presence timeout: 30 seconds (default).
6. Session lifetime: 24 hours (default).
7. Upload limit: 100 MB per file (default).
8. Mesh checks: configured stub addresses (default).

Open point carried forward: the TypeScript compiler is Apache-2.0 (see decisions.md).

## 2026-12-10: T11 needs a SHA-256 crate (decision needed)
- Task T11 requires a download whose SHA-256 matches the upload. The approved manifest (spec section 3) has no hashing crate.
- Option A (recommended): add `sha2 = "0.10"` (dual MIT OR Apache-2.0, consumed under MIT, the same rule as ryu). It passes the licence check, and the change is one line in Cargo.toml. It changes the approved manifest, so it needs your OK.
- Option B: hand-write SHA-256 in the project. No dependency change, but it is code to maintain and test, and I would not recommend it.
- Until you answer: T11 stays unticked. The 100 MB limit and the storage path (T11 parts, src/files.rs) are built and tested. The upload route, download route and the files table row wait on the hash.

## 2026-12-10: T13 needs a licence decision on TypeScript (decision needed)
- T13 builds the web client with TypeScript. The spec (section 2B) names TypeScript, but section 1 says zero Apache-2.0 dependencies. The TypeScript compiler (npm package `typescript`) is Apache-2.0-only.
- Option A: install TypeScript as a build-time tool only (not shipped in the binary), and record that exception in REPORT.md. This is the earlier decision, still open.
- Option B (recommended if the rule is strict): write the client in plain JavaScript with no compiler, so there is no Apache-2.0 package in the project at all. The spec's "TypeScript" line would then be dropped.
- Option C: a TypeScript-compatible tool that is MIT (for example esbuild, which is MIT, with TypeScript syntax). It keeps TypeScript source but is a different toolchain from the one the spec names.
- Also needed for T13: the server start-up (main.rs) that serves the static files and routes. Not built yet. I will build it once you answer.
- Until you answer: T13 stays unticked. T14 depends on it.

## 2026-12-16: mesh bind and live presence (still open, does not block T13 or T14)
- The browser run is done on loopback (browser-run/). The shipped binary still only binds to
  a tpt-mesh address, so the mesh bind is unverified. Presence is unverified too, since the
  heartbeat accepts only mesh addresses.
- Options are unchanged: run tpt-mesh on a test machine (A), a loopback alias for 100.64.0.1 (B,
  needs your OK for a network change), or a test-only bypass (C, not recommended).

## 2026-12-16: invite email and signatures (decision needed)
- tpt-identity is an OIDC provider. Its magic link is POST /auth/magiclink/request (202, no
  token returned, email sent over SMTP) and GET /auth/magiclink/verify, which signs the user
  in on the identity server. It does not offer the spec's POST /api/v1/invites/comms and
  /validate endpoints.
- tpt-swarm has no email delivery. Email would have to come from tpt-identity's SMTP settings.
- tpt-mesh has a per-user status route, not the node-ID endpoint in spec 5A.
- Options: (1) tpt-comms becomes an OIDC client of tpt-identity, which needs JWT signature
  verification, and no approved crate does that yet; (2) tpt-identity gets the spec's invite
  endpoints (a change in that repo); (3) keep invites local, with no email and no signatures, as now.
- Until you choose, invites stay local (option 3).
- RESOLVED internally (2026-12-16, later the same day, at the person's request "create internal
  versions of what we do need"): invites are HMAC-SHA256 signed by tpt-comms itself (no new crate),
  and the link is emailed through TPT_COMMS_SMTP or written to data/outbox. See decisions.md.
  The external contract is still not met. Open only if tpt-identity or tpt-swarm should later
  own invites instead.

## 2026-12-16: where the browser run happens (resolved, see the entry above)
- The server only binds to a tpt-mesh address (100.64.0.0/10). This machine has none, so the
  browser run cannot happen here. Everything else in T13 is built and builds.
- Option A (recommended): run tpt-mesh on the test machine, then run `scripts\run.ps1 -Bind <mesh ip>:8080 -DevLogin -Seed <your email>`.
- Option B: add 100.64.0.1 as a loopback alias on this machine. It is a network change, so it needs your OK.
- Option C: a test-only bypass of the bind guard. Not recommended.
- Until you answer: T13 and T14 stay unticked. Nothing else is blocked.

## 2026-12-17: mesh node check and mesh key binding (resolved internally)
- Built inside tpt-comms, as asked: each browser has a random device ID, bound to one user by its hash. The WebSocket and heartbeat require it. See decisions.md, 2026-12-17.
- Still open: the HTTP API is not device-bound yet (cookie and session only). Say if it should be.
- Still open: no tpt-mesh node-ID endpoint is used. The mesh address check (bind and heartbeat) is the only mesh-side check.
