# tpt-comms

Team chat for a tpt-mesh. One Rust binary serves the API, the WebSocket and the web
client. Data lives in one SQLite file. Nothing is exposed to the public internet: the
server only binds to a tpt-mesh address (100.64.0.0/10). See [spec.txt](spec.txt) for the
design and [REPORT.md](REPORT.md) for what is built and what is not.

## What you need

- Rust with cargo (stable)
- The WebAssembly target: `rustup target add wasm32-unknown-unknown`
- Trunk 0.21 or later: `cargo install trunk`
- cargo-deny, for the audit step only: `cargo install cargo-deny`

## Quick start

```powershell
# 1. Build the web client (writes web\dist)
cd web; trunk build --release; cd ..

# 2. Start the server on your tpt-mesh address, with your first admin.
#    -DevLogin turns on sign-in by email, for testing only. Real people sign in through invite links, on the device they accept on.
.\scripts\run.ps1 -Bind 100.64.0.1:8080 -Seed you@example.com -DevLogin

# 3. Open http://100.64.0.1:8080 from a machine on the mesh and sign in with that email
```

`run.ps1` builds the server, runs `doctor`, seeds the admin if you ask, and starts the
server. If `doctor` shows a failure, the server does not start.

Without `-DevLogin`, nobody can sign in. The server still runs and the web page loads, but
the sign-in step returns 404.

## Commands

All commands use the same settings as the server (see below).

| Command | What it does |
|---|---|
| `tpt-comms-server seed <email>` | Creates an admin, the workspace **TPT** and channel **#general** on the first run. Safe to run again. |
| `tpt-comms-server doctor` | Checks the schema, users and admins, the bind address, the web client, stored files and dev login. Changes nothing. Exits 1 on a failure. |
| `tpt-comms-server backup <file.sqlite3>` | Writes a consistent copy of the database. Safe while the server is running. Refuses to overwrite. |
| `tpt-comms-server backup-to <folder>` | Writes a dated copy (`comms-<date>-<time>.sqlite3`) and keeps only the newest `TPT_COMMS_BACKUP_KEEP` copies. Used by the scheduled backup. |

## Settings (environment variables)

| Variable | Default | Meaning |
|---|---|---|
| `TPT_COMMS_BIND` | `100.64.0.1:8080` | Address to listen on. Must be a tpt-mesh address; anything else is refused. |
| `TPT_COMMS_DB` | `data/comms.sqlite3` | The database file. Files are stored in `data\files\` next to it. |
| `TPT_COMMS_WEB` | `web/dist` | The built web client. |
| `TPT_COMMS_DEV_LOGIN` | off | Set to `1` to enable sign-in by email with no check. For testing only. |
| `TPT_COMMS_BACKUP_KEEP` | `14` | How many dated copies `backup-to` keeps. |
| `TPT_COMMS_SMTP` | unset | `host:port` of a mail relay on the mesh. Invite emails are sent through it, with no TLS and no login. Unset means the outbox (below). |
| `TPT_COMMS_MAIL_FROM` | `tpt-comms@localhost` | The sender address on invite emails. |
| `TPT_COMMS_PUBLIC_URL` | `http://<TPT_COMMS_BIND>` | The address put in invite links, for example `http://100.64.0.1:8080`. |

**Outbox.** With no `TPT_COMMS_SMTP`, each invite email is written to `data\outbox\` as a
`.eml` file. The file holds a live invite link. Keep that folder private, and delete files once
they are used. The outbox is the only delivery path until a relay is set.

## Using it

- **Channels.** Admins create workspaces and channels, and add members (API below).
  Members see only the channels they belong to.
- **Messages.** Channel history loads when you open a channel. Messages arrive live.
- **Presence.** The browser sends a heartbeat every 10 seconds. A member counts as online
  for 30 seconds after their last heartbeat.
- **Files.** Attach a file in a channel with the Files picker. Maximum size is 100 MB. Each
  file's SHA-256 is checked on download.
- **Search.** The search box searches the open channel. Every word you type must match.
  Direct messages are not searched.
- **Invites.** An admin types an email in "Invite someone". The server emails the link to that
  address (through `TPT_COMMS_SMTP`, or to the outbox folder). The admin never sees the link.
  The link works once, within 15 minutes. Opening it creates the account, adds the person to
  #general and signs them in. If the email cannot be sent, no invite is kept.
- **Devices.** Each browser makes a random device ID (sent with every request) and keeps it in local storage. The server
  binds it to one account on the first accept or sign-in. Another browser cannot use that account
  (403 on accept). If a browser's storage is cleared, an admin resets the device with
  `POST /api/users/{id}/reset-device`, and the person accepts a new invite.
- **Bots.** An admin creates a bot for one channel and gets its token once. The bot posts with
  `Authorization: Bearer <token>`. Its messages show live to the channel. Revoke a bot to stop it.

## API

All routes need a session cookie (from sign-in) and this browser's device ID, sent as `?node=<id>` or the `x-tpt-node` header, except `/api/health`, the invite accept, and dev login (which binds the device). Sign-in attempts are limited to 20 per address per 15 minutes.

| Method and path | Who | Purpose |
|---|---|---|
| `GET /api/health` | anyone | Status and version. |
| `GET /api/workspaces` | signed in | The workspace and channel tree you can see. |
| `POST /api/workspaces` | admin | Create a workspace. |
| `POST /api/workspaces/{id}/channels` | admin | Create a channel. |
| `POST /api/channels/{id}/members` | admin | Add a member. |
| `GET /api/channels/{id}/messages` | member | The latest 100 messages, oldest first. |
| `GET /api/channels/{id}/members` | member | Members with an online flag. |
| `GET /api/channels/{id}/files` | member | Files in the channel, newest first. |
| `POST /api/files?channel=..&name=..` | member | Upload the request body. Returns `201 {"id"}`. |
| `GET /api/files/{id}` | member | Download. |
| `POST /api/presence/heartbeat?node=..` | signed in, from the session's mesh address, on the bound device | Presence heartbeat. |
| `GET /api/search?q=..&channel=..` | signed in | Search channel messages you can see. `channel` is optional. |
| `POST /api/invites` `{"email","role"}` | admin | Create an invite and email the link. Returns `201 {"sent_to","delivery","expires_in_seconds"}`. No token or link in the reply. 503 if the mail could not be sent. |
| `POST /api/invites/accept` `{"token","node_id"}` | no session | Accept an invite on this device. Returns 200 and sets the session cookie. 410 if expired or used. 403 if the account or device belongs to another. |
| `POST /api/users/{id}/reset-device` | admin | Unbind a user's device and end their sessions, so they accept a new invite. Returns 204. |
| `POST /api/bots` `{"name","channel_id"}` | admin | Create a bot. Returns `201 {"user_id","token"}`. The token is shown once. |
| `POST /api/bots/{user_id}/revoke` | admin | Stop a bot's token. Returns 204. |
| `POST /api/bot/messages` `{"body"}` | bot token (Bearer) | Post to the bot's channel. Returns `201 {"id"}`. |
| `ws://…/ws?node=..` | signed in, on the bound device | Live messages. Send `{"channel": id, "body": "..."}` or `{"to": user_id, "body": "..."}`. |

## Backup and restore

- **Take a backup:** `tpt-comms-server backup D:\backups\comms-2026-12-16.sqlite3`. This
  works while the server runs.
- **Restore:** stop the server, copy the backup over `data\comms.sqlite3`, and start the
  server again.
- **Files are not in the backup.** Copy the `data\files\` folder separately. A backup
  without its files has message history but broken downloads.
- **Schedule it.** Run once, in a normal PowerShell window:
  `.\scripts\schedule-backup.ps1 -Dir D:\backups\tpt-comms -Time 02:00 -Keep 14`.
  It registers a daily Windows task called `tpt-comms backup`. Its log is `backup.log` in
  the backup folder. Test it by hand first with `.\scripts\backup-now.ps1 -Dir <folder>`.
  The schedule does not copy `data\files\`.

## Develop and check

```powershell
.\scripts\check.ps1              # web build, tests, release build, licence and advisory audit
.\scripts\check.ps1 -SkipDeny    # the same, without the audit (for offline work)
cargo test                       # server tests only (69 tests; 1 ignored browser harness)
```

The project's working notes are in [todo.md](todo.md), [decisions.md](decisions.md) and
[OPEN_QUESTIONS.md](OPEN_QUESTIONS.md).

## Known limits

- Invites are signed and checked here (HMAC-SHA256 with a server key), not by tpt-identity
  (see decisions.md). The mail relay is plain SMTP with no TLS, so it relies on the mesh. Accepting
  an invite is not rate-limited.
- Sign-in by email (`TPT_COMMS_DEV_LOGIN`) is still a stand-in for testing.
- The browser run (`browser-run/`) passes on loopback only. The mesh bind is not tested: it needs
  a tpt-mesh address on the test machine (see OPEN_QUESTIONS.md).
- Presence is from browser heartbeats, sent only from the bound device.
- Session tokens are stored hashed. Sessions from before this change no longer work; people sign in again.
- Sessions are stored in plain text in the database file. Keep the file private.

Full list: [REPORT.md](REPORT.md).
