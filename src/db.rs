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
    id          TEXT PRIMARY KEY,
    email       TEXT NOT NULL UNIQUE,
    role        TEXT NOT NULL CHECK (role IN ('admin', 'member')),
    created_at  TEXT NOT NULL
);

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
    conn.execute_batch(SCHEMA)
}

#[cfg(test)]
mod tests {
    use super::*;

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
