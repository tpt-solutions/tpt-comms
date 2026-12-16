//! Operator tools: `backup` and `doctor` (spec section 4, "Backup by file copy").
//!
//! `backup` writes a consistent copy with VACUUM INTO. It reads through one transaction,
//! so it is safe while the server is running. A plain file copy is not (see REPORT.md).
//! `doctor` checks the install and prints what to fix, without changing anything.

use crate::bind::check_bind_addr;
use rusqlite::{Connection, Result};
use std::net::SocketAddr;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub level: Level,
    pub text: String,
}

fn check(level: Level, text: impl Into<String>) -> Check {
    Check { level, text: text.into() }
}

/// Writes a consistent copy of the database to `dest`. Refuses to overwrite an existing file.
pub fn backup(conn: &Connection, dest: &Path) -> std::result::Result<(), String> {
    if dest.exists() {
        return Err(format!("{} already exists; choose a new file name", dest.display()));
    }
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = dest.to_str().ok_or("backup path is not valid text")?;
    conn.execute("VACUUM INTO ?1", [text]).map(|_| ()).map_err(|e| e.to_string())
}

fn count(conn: &Connection, table: &str) -> Result<i64> {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
}

/// Checks the install. Nothing is changed.
/// `bind` is the TPT_COMMS_BIND value, `web_dir` is where the client is served from.
pub fn doctor(conn: &Connection, bind: &str, web_dir: &Path, files_root: &Path, dev_login: bool) -> Vec<Check> {
    let mut out = Vec::new();

    let tables = ["users", "workspaces", "channels", "memberships", "messages", "files", "sessions"];
    let missing: Vec<&str> = tables
        .iter()
        .copied()
        .filter(|t| count(conn, t).is_err())
        .collect();
    if missing.is_empty() {
        out.push(check(Level::Ok, "database schema is complete"));
    } else {
        out.push(check(Level::Fail, format!("database is missing tables: {}", missing.join(", "))));
    }

    match count(conn, "users") {
        Ok(0) => out.push(check(Level::Warn, "no users yet: run `tpt-comms-server seed <your email>`")),
        Ok(n) => {
            let admins: i64 = conn
                .query_row("SELECT COUNT(*) FROM users WHERE role = 'admin'", [], |r| r.get(0))
                .unwrap_or(0);
            if admins == 0 {
                out.push(check(Level::Warn, format!("{n} users but no admin: nobody can create channels")));
            } else {
                out.push(check(Level::Ok, format!("{n} users, {admins} admin")));
            }
        }
        Err(_) => {}
    }

    match bind.parse::<SocketAddr>() {
        Ok(addr) => match check_bind_addr(addr) {
            Ok(_) => out.push(check(Level::Ok, format!("bind address {addr} is a mesh address"))),
            Err(e) => out.push(check(Level::Fail, e.to_string())),
        },
        Err(e) => out.push(check(Level::Fail, format!("TPT_COMMS_BIND {bind} is not an address: {e}"))),
    }

    if web_dir.join("index.html").is_file() {
        out.push(check(Level::Ok, format!("web client found in {}", web_dir.display())));
    } else {
        out.push(check(
            Level::Warn,
            format!("no web client in {}: run `trunk build --release` in web/", web_dir.display()),
        ));
    }

    let mut stmt = match conn.prepare("SELECT stored_path FROM files") {
        Ok(s) => s,
        Err(_) => {
            out.push(check(Level::Fail, "cannot read the files table"));
            return out;
        }
    };
    let paths: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .map(|rows| rows.filter_map(|p| p.ok()).collect())
        .unwrap_or_default();
    let missing_files = paths.iter().filter(|p| !Path::new(p.as_str()).is_file()).count();
    if missing_files == 0 {
        out.push(check(Level::Ok, format!("{} stored files present", paths.len())));
    } else {
        out.push(check(
            Level::Fail,
            format!("{missing_files} of {} stored files are missing on disk (under {})", paths.len(), files_root.display()),
        ));
    }

    if dev_login {
        out.push(check(Level::Warn, "dev login is ON (TPT_COMMS_DEV_LOGIN=1): not for real use"));
    } else {
        out.push(check(Level::Ok, "dev login is off"));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::server::seed;

    fn temp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("tpt-comms-admin-{}-{name}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn backup_is_a_readable_copy_taken_while_the_connection_is_open() {
        let conn = Connection::open_in_memory().unwrap();
        db::init(&conn).unwrap();
        seed(&conn, "alice@tpt.local").unwrap();

        let dir = temp("backup");
        let dest = dir.join("copy.sqlite3");
        backup(&conn, &dest).unwrap();
        // The original connection is still usable after the backup.
        assert_eq!(count(&conn, "users").unwrap(), 1);

        let restored = db::open(&dest).unwrap();
        assert_eq!(count(&restored, "users").unwrap(), 1);
        assert_eq!(count(&restored, "channels").unwrap(), 1);
        assert_eq!(count(&restored, "memberships").unwrap(), 1);

        // Refuses to overwrite.
        assert!(backup(&conn, &dest).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn doctor_flags_missing_admin_web_client_and_bad_bind() {
        let conn = Connection::open_in_memory().unwrap();
        db::init(&conn).unwrap();
        let web = temp("nowebclient");
        let files = temp("files");

        let checks = doctor(&conn, "8.8.8.8:8080", &web, &files, false);
        let has = |level: Level, needle: &str| checks.iter().any(|c| c.level == level && c.text.contains(needle));
        assert!(has(Level::Warn, "no users yet"));
        assert!(has(Level::Fail, "not a tpt-mesh address") || has(Level::Fail, "refusing to bind"));
        assert!(has(Level::Warn, "no web client"));
        assert!(has(Level::Ok, "database schema is complete"));
        assert!(has(Level::Ok, "dev login is off"));
    }

    #[test]
    fn doctor_passes_a_seeded_install_with_a_mesh_bind() {
        let conn = Connection::open_in_memory().unwrap();
        db::init(&conn).unwrap();
        seed(&conn, "alice@tpt.local").unwrap();
        let web = temp("web");
        std::fs::create_dir_all(&web).unwrap();
        std::fs::write(web.join("index.html"), "<html></html>").unwrap();

        let checks = doctor(&conn, "100.64.0.1:8080", &web, &temp("files"), true);
        assert!(checks.iter().all(|c| c.level != Level::Fail), "{checks:?}");
        assert!(checks.iter().any(|c| c.level == Level::Warn && c.text.contains("dev login is ON")));
        let _ = std::fs::remove_dir_all(&web);
    }
}
