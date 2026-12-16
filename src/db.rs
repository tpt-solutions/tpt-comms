//! SQLite schema and storage setup (spec sections 2A and 4).
//!
//! One .sqlite3 file holds everything, so a backup is a file copy.

use rusqlite::{Connection, Result};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// One shared connection for the server. Requests lock it for each query.
pub type Db = Arc<Mutex<Connection>>;

/// Creates every table the MVP needs. Safe to run on an existing database.
pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS users (
    id              TEXT PRIMARY KEY,
    email           TEXT NOT NULL UNIQUE,
    role            TEXT NOT NULL CHECK (role IN ('admin', 'member')),
    created_at      TEXT NOT NULL,
    -- SHA-256 of the device's node ID (see auth.rs). One device per user, one user per device.
    mesh_node_hash  TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS users_mesh_node ON users(mesh_node_hash);

CREATE TABLE IF NOT EXISTS workspaces (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    created_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS channels (
    id            TEXT PRIMARY KEY,
    workspace_id  TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name          TEXT NOT NULL,
    created_at    TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS memberships (
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    channel_id  TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, channel_id)
);

-- A message goes to a channel or to one user (a direct message), never both.
CREATE TABLE IF NOT EXISTS messages (
    id            TEXT PRIMARY KEY,
    sender_id     TEXT NOT NULL REFERENCES users(id),
    channel_id    TEXT REFERENCES channels(id) ON DELETE CASCADE,
    recipient_id  TEXT REFERENCES users(id),
    body          TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    CHECK ((channel_id IS NULL) <> (recipient_id IS NULL))
);

CREATE TABLE IF NOT EXISTS files (
    id           TEXT PRIMARY KEY,
    uploader_id  TEXT NOT NULL REFERENCES users(id),
    channel_id   TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    file_name    TEXT NOT NULL,
    stored_path  TEXT NOT NULL,
    size_bytes   INTEGER NOT NULL,
    sha256       TEXT NOT NULL,
    created_at   TEXT NOT NULL
);

-- Session cookies. Each session is tied to the mesh IP it was issued to.
CREATE TABLE IF NOT EXISTS sessions (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    mesh_ip     TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL
);

-- Admin invite links. Only the SHA-256 of the token is stored. Single use, 15 minutes.
CREATE TABLE IF NOT EXISTS invites (
    token_hash  TEXT PRIMARY KEY,
    email       TEXT NOT NULL,
    role        TEXT NOT NULL CHECK (role IN ('admin', 'member')),
    issued_by   TEXT NOT NULL REFERENCES users(id),
    issued_at   INTEGER NOT NULL,
    used_at     INTEGER
);

-- Bot tokens. A bot is a user; its token can post only to its own channel.
CREATE TABLE IF NOT EXISTS bot_tokens (
    token_hash  TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL UNIQUE REFERENCES users(id) ON DELETE CASCADE,
    channel_id  TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    created_at  TEXT NOT NULL,
    revoked_at  TEXT
);

-- Server settings. Holds the invite signing key (see signing.rs).
CREATE TABLE IF NOT EXISTS settings (
    key    TEXT PRIMARY KEY,
    value  TEXT NOT NULL
);

-- Full-text search over channel and direct messages, kept in step by triggers.
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(body, content='messages', content_rowid='rowid');
CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(rowid, body) VALUES (new.rowid, new.body);
END;
CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, body) VALUES ('delete', old.rowid, old.body);
END;
";

/// Opens (or creates) the database file, turns on foreign keys, and applies the schema.
pub fn open(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    init(&conn)?;
    Ok(conn)
}

/// Applies the schema to an open connection.
pub fn init(conn: &Connection) -> Result<()> {
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    let had_search_index: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE name = 'messages_fts'",
        [],
        |r| r.get(0),
    )?;
    // Databases made before device binding have no mesh_node_hash column. Add it before the schema
    // creates the index on it. A new database gets the column from CREATE TABLE.
    let users_table: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'users'",
        [],
        |r| r.get(0),
    )?;
    let has_node_column: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('users') WHERE name = 'mesh_node_hash'",
        [],
        |r| r.get(0),
    )?;
    if users_table == 1 && has_node_column == 0 {
        conn.execute_batch("ALTER TABLE users ADD COLUMN mesh_node_hash TEXT;")?;
    }
    conn.execute_batch(SCHEMA)?;
    if had_search_index == 0 {
        // Existing messages from before search was added must be indexed too.
        conn.execute_batch("INSERT INTO messages_fts(messages_fts) VALUES ('rebuild');")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_index_is_rebuilt_for_messages_saved_before_it_existed() {
        let conn = Connection::open_in_memory().unwrap();
        init(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, role, created_at) VALUES ('u', 'u@tpt.local', 'member', '2026-12-10T00:00:00Z');
             INSERT INTO workspaces (id, name, created_at) VALUES ('w', 'TPT', '2026-12-10T00:00:00Z');
             INSERT INTO channels (id, workspace_id, name, created_at) VALUES ('c', 'w', 'general', '2026-12-10T00:00:00Z');
             INSERT INTO memberships (user_id, channel_id) VALUES ('u', 'c');
             DROP TRIGGER messages_ai; DROP TRIGGER messages_ad; DROP TABLE messages_fts;
             INSERT INTO messages (id, sender_id, channel_id, recipient_id, body, created_at)
               VALUES ('old', 'u', 'c', NULL, 'written before search existed', '2026-12-10T00:00:00Z');",
        )
        .unwrap();
        init(&conn).unwrap();
        let hits = crate::routes::search_messages(&conn, "u", "before", None).unwrap();
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn schema_creates_tables() {
        let conn = Connection::open_in_memory().unwrap();
        init(&conn).unwrap();

        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .unwrap();
        let tables: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_>>()
            .unwrap();

        for expected in ["users", "workspaces", "channels", "memberships", "messages", "files"] {
            assert!(tables.iter().any(|t| t == expected), "missing table {expected}; found {tables:?}");
        }

        // Running it again on the same database must not fail.
        init(&conn).unwrap();
    }

    /// Backup is a file copy: close the database, copy the .sqlite3 file, and open the copy.
    #[test]
    fn copied_sqlite_file_restores_all_data() {
        let dir = std::env::temp_dir().join(format!("tpt-comms-backup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let original = dir.join("comms.sqlite3");
        let copy = dir.join("backup.sqlite3");

        {
            let conn = open(&original).unwrap();
            conn.execute_batch(
                "INSERT INTO users (id, email, role, created_at) VALUES ('alice', 'alice@example.test', 'admin', 'x');
                 INSERT INTO users (id, email, role, created_at) VALUES ('bob', 'bob@example.test', 'member', 'x');
                 INSERT INTO workspaces (id, name, created_at) VALUES ('w1', 'TPT', 'x');
                 INSERT INTO channels (id, workspace_id, name, created_at) VALUES ('c1', 'w1', 'general', 'x');
                 INSERT INTO memberships (user_id, channel_id) VALUES ('alice', 'c1');
                 INSERT INTO messages (id, sender_id, channel_id, recipient_id, body, created_at)
                   VALUES ('m1', 'alice', 'c1', NULL, 'hello channel', 'x');
                 INSERT INTO messages (id, sender_id, channel_id, recipient_id, body, created_at)
                   VALUES ('m2', 'alice', NULL, 'bob', 'hello bob', 'x');
                 INSERT INTO files (id, uploader_id, channel_id, file_name, stored_path, size_bytes, sha256, created_at)
                   VALUES ('f1', 'alice', 'c1', 'plan.pdf', 'files/alice/c1/f1-plan.pdf', 5, 'abc', 'x');",
            )
            .unwrap();
        } // connection dropped here, so the file is closed before copying

        std::fs::copy(&original, &copy).unwrap();

        let restored = open(&copy).unwrap();
        let count = |sql: &str| -> i64 { restored.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(count("SELECT COUNT(*) FROM workspaces WHERE name = 'TPT'"), 1);
        assert_eq!(count("SELECT COUNT(*) FROM channels WHERE name = 'general'"), 1);
        assert_eq!(count("SELECT COUNT(*) FROM messages WHERE body IN ('hello channel', 'hello bob')"), 2);
        assert_eq!(count("SELECT COUNT(*) FROM files WHERE file_name = 'plan.pdf' AND size_bytes = 5"), 1);
        drop(restored);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod migration_tests {
    use super::*;

    #[test]
    fn a_database_from_before_device_binding_gets_the_column() {
        let conn = Connection::open_in_memory().unwrap();
        // The old users table, with no device column, and one existing user.
        conn.execute_batch(
            "CREATE TABLE users (id TEXT PRIMARY KEY, email TEXT NOT NULL UNIQUE,
             role TEXT NOT NULL CHECK (role IN ('admin', 'member')), created_at TEXT NOT NULL);
             INSERT INTO users (id, email, role, created_at) VALUES ('old', 'old@tpt.local', 'admin', 'x');",
        )
        .unwrap();
        init(&conn).unwrap();
        let has: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_table_info('users') WHERE name = 'mesh_node_hash'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(has, 1);
        let kept: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, 1);
        assert!(crate::auth::bind_node(&conn, "old", "device-dddddddddddddddd").unwrap());
    }
}
