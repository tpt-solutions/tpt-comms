//! File upload storage rules (spec section 4, "File Sharing", and T11).
//!
//! Files are stored under <root>/files/<user_id>/<channel_id>/. Uploads over
//! 100 MB are refused. Each file's SHA-256 is recorded on upload and checked
//! on download. Only channel members can download.

use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// Largest accepted upload, 100 MB (decisions log, default from the person).
pub const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum FileError {
    TooLarge { size: u64 },
    NotFound,
    Forbidden,
    HashMismatch,
    Io(String),
    Db(String),
}

impl From<rusqlite::Error> for FileError {
    fn from(e: rusqlite::Error) -> Self {
        FileError::Db(e.to_string())
    }
}

impl From<std::io::Error> for FileError {
    fn from(e: std::io::Error) -> Self {
        FileError::Io(e.to_string())
    }
}

/// Refuses an upload larger than 100 MB.
pub fn check_size(size: u64) -> Result<(), FileError> {
    if size > MAX_FILE_BYTES {
        Err(FileError::TooLarge { size })
    } else {
        Ok(())
    }
}

/// Lower-case hex SHA-256 of the bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Keeps only the last path component, and replaces anything unsafe, so a
/// client cannot write outside its own folder with a name like "../../x".
pub fn safe_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| if c.is_control() || c == ':' { '_' } else { c })
        .collect();
    match cleaned.trim() {
        "" | "." | ".." => "file".to_string(),
        s => s.to_string(),
    }
}

/// The storage path: <root>/files/<user_id>/<channel_id>/<file_id>-<safe name>.
pub fn stored_path(root: &Path, user_id: &str, channel_id: &str, file_id: &str, name: &str) -> PathBuf {
    root.join("files")
        .join(user_id)
        .join(channel_id)
        .join(format!("{file_id}-{}", safe_file_name(name)))
}

/// Saves an upload to disk and records it in the files table. Returns the file id.
/// The uploader must be a member of the channel.
pub fn store(
    conn: &Connection,
    root: &Path,
    uploader_id: &str,
    channel_id: &str,
    file_name: &str,
    bytes: &[u8],
    now: &str,
) -> Result<String, FileError> {
    check_size(bytes.len() as u64)?;
    if !is_member(conn, uploader_id, channel_id)? {
        return Err(FileError::Forbidden);
    }
    let file_id = uuid::Uuid::new_v4().to_string();
    let path = stored_path(root, uploader_id, channel_id, &file_id, file_name);
    fs::create_dir_all(path.parent().expect("stored path has a parent"))?;
    fs::write(&path, bytes)?;
    conn.execute(
        "INSERT INTO files (id, uploader_id, channel_id, file_name, stored_path, size_bytes, sha256, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            file_id,
            uploader_id,
            channel_id,
            safe_file_name(file_name),
            path.to_string_lossy(),
            bytes.len() as i64,
            sha256_hex(bytes),
            now
        ],
    )?;
    Ok(file_id)
}

/// Returns the file's name and bytes after checking that the user is a member of the
/// channel and that the bytes still match the SHA-256 recorded at upload.
pub fn fetch_named(conn: &Connection, user_id: &str, file_id: &str) -> Result<(String, Vec<u8>), FileError> {
    let row: Option<(String, String, String, String)> = conn
        .query_row(
            "SELECT channel_id, stored_path, sha256, file_name FROM files WHERE id = ?1",
            params![file_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let (channel_id, stored, expected, name) = row.ok_or(FileError::NotFound)?;
    if !is_member(conn, user_id, &channel_id)? {
        return Err(FileError::Forbidden);
    }
    let bytes = fs::read(&stored)?;
    if sha256_hex(&bytes) != expected {
        return Err(FileError::HashMismatch);
    }
    Ok((name, bytes))
}

/// One stored file's metadata, as listed to channel members.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FileInfo {
    pub id: String,
    pub file_name: String,
    pub size_bytes: i64,
    pub uploader_id: String,
    pub created_at: String,
}

/// Files shared in a channel, newest first. Members only.
pub fn list_for_channel(conn: &Connection, user_id: &str, channel_id: &str) -> Result<Vec<FileInfo>, FileError> {
    if !is_member(conn, user_id, channel_id)? {
        return Err(FileError::Forbidden);
    }
    let mut stmt = conn.prepare(
        "SELECT id, file_name, size_bytes, uploader_id, created_at FROM files
         WHERE channel_id = ?1 ORDER BY rowid DESC",
    )?;
    let rows = stmt.query_map(params![channel_id], |r| {
        Ok(FileInfo {
            id: r.get(0)?,
            file_name: r.get(1)?,
            size_bytes: r.get(2)?,
            uploader_id: r.get(3)?,
            created_at: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// True when the user is a member of the channel.
pub fn is_member(conn: &Connection, user_id: &str, channel_id: &str) -> Result<bool, FileError> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM memberships WHERE user_id = ?1 AND channel_id = ?2",
            params![user_id, channel_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh database with alice (member) in channel c1, and bob not in it.
    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::db::init(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, role, created_at) VALUES
               ('alice', 'alice@tpt.local', 'member', '2026-12-10T00:00:00Z'),
               ('bob', 'bob@tpt.local', 'member', '2026-12-10T00:00:00Z');
             INSERT INTO workspaces (id, name, created_at) VALUES ('w1', 'TPT', '2026-12-10T00:00:00Z');
             INSERT INTO channels (id, workspace_id, name, created_at) VALUES ('c1', 'w1', 'general', '2026-12-10T00:00:00Z');
             INSERT INTO memberships (user_id, channel_id) VALUES ('alice', 'c1');",
        )
        .unwrap();
        conn
    }

    fn temp_root() -> PathBuf {
        std::env::temp_dir().join(format!("tpt-comms-test-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn upload_over_100mb_is_refused() {
        assert_eq!(check_size(MAX_FILE_BYTES), Ok(()));
        assert_eq!(
            check_size(MAX_FILE_BYTES + 1),
            Err(FileError::TooLarge { size: MAX_FILE_BYTES + 1 })
        );
    }

    #[test]
    fn upload_stored_under_user_and_channel() {
        let root = Path::new("data");
        let path = stored_path(root, "alice", "general", "f1", "plan.pdf");
        assert_eq!(path, Path::new("data").join("files").join("alice").join("general").join("f1-plan.pdf"));
    }

    #[test]
    fn traversal_in_file_name_stays_in_channel_folder() {
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name("..\\..\\boot.ini"), "boot.ini");
        assert_eq!(safe_file_name(".."), "file");
        assert_eq!(safe_file_name("a:b"), "a_b");
    }

    #[test]
    fn upload_stored_on_disk_and_download_matches_sha256() {
        let conn = setup();
        let root = temp_root();
        let data = b"hello";
        let id = store(&conn, &root, "alice", "c1", "hello.txt", data, "2026-12-10T00:00:00Z").unwrap();

        let stored: String = conn
            .query_row("SELECT stored_path FROM files WHERE id = ?1", params![id], |r| r.get(0))
            .unwrap();
        assert!(stored.contains(&format!("files{0}alice{0}c1{0}", std::path::MAIN_SEPARATOR)), "stored at {stored}");
        assert_eq!(
            sha256_hex(data),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(fetch_named(&conn, "alice", &id).unwrap().1, data);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn download_refused_for_non_member() {
        let conn = setup();
        let root = temp_root();
        let id = store(&conn, &root, "alice", "c1", "a.txt", b"x", "2026-12-10T00:00:00Z").unwrap();
        assert_eq!(fetch_named(&conn, "bob", &id).map(|(_, b)| b), Err(FileError::Forbidden));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tampered_file_fails_hash_check() {
        let conn = setup();
        let root = temp_root();
        let id = store(&conn, &root, "alice", "c1", "a.txt", b"original", "2026-12-10T00:00:00Z").unwrap();
        let stored: String = conn
            .query_row("SELECT stored_path FROM files WHERE id = ?1", params![id], |r| r.get(0))
            .unwrap();
        fs::write(&stored, b"changed").unwrap();
        assert_eq!(fetch_named(&conn, "alice", &id).map(|(_, b)| b), Err(FileError::HashMismatch));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn non_member_cannot_upload() {
        let conn = setup();
        let root = temp_root();
        assert_eq!(
            store(&conn, &root, "bob", "c1", "a.txt", b"x", "2026-12-10T00:00:00Z"),
            Err(FileError::Forbidden)
        );
        let _ = fs::remove_dir_all(&root);
    }
}
