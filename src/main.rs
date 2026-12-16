mod admin;
mod api;
mod auth;
mod bind;
mod bots;
mod chat;
mod clock;
mod db;
mod files;
mod invite;
mod invites;
mod mail;
mod presence;
mod routes;
mod server;
mod signing;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::exit;
use std::sync::{Arc, Mutex};

/// Start-up settings, all from environment variables with defaults:
/// TPT_COMMS_BIND (mesh address, default 100.64.0.1:8080), TPT_COMMS_DB (default
/// data/comms.sqlite3), TPT_COMMS_WEB (built client, default web/dist), and
/// TPT_COMMS_DEV_LOGIN=1 to enable the dev login route. Files go under the folder
/// that holds the database (data/files/...).
/// Invite email: TPT_COMMS_SMTP=host:port sends through a relay on the mesh (no TLS).
/// Without it, each email is written to data/outbox/ as a .eml file (it holds live links).
/// TPT_COMMS_MAIL_FROM (default tpt-comms@localhost) and TPT_COMMS_PUBLIC_URL (default
/// http://<TPT_COMMS_BIND>) set the sender and the link's address.
///
/// Subcommands (run them with the server stopped or running):
///   seed <email>      create the first admin and the TPT workspace with #general
///   backup <file>     write a consistent copy of the database (safe while running)
///   backup-to <dir>   write a dated copy into dir, keeping the newest TPT_COMMS_BACKUP_KEEP (default 14)
///   doctor            check the install and print what to fix
#[tokio::main]
async fn main() {
    tracing_subscriber::fmt::init();

    let db_path = std::env::var("TPT_COMMS_DB").unwrap_or_else(|_| "data/comms.sqlite3".into());
    if let Some(parent) = Path::new(&db_path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let conn = db::open(Path::new(&db_path)).unwrap_or_else(|e| {
        eprintln!("cannot open database {db_path}: {e}");
        exit(1)
    });
    let files_root: PathBuf = Path::new(&db_path).parent().unwrap_or(Path::new(".")).to_path_buf();
    let bind_text = std::env::var("TPT_COMMS_BIND").unwrap_or_else(|_| "100.64.0.1:8080".into());
    let web_dir = PathBuf::from(std::env::var("TPT_COMMS_WEB").unwrap_or_else(|_| "web/dist".into()));
    let dev_login = std::env::var("TPT_COMMS_DEV_LOGIN").map(|v| v == "1").unwrap_or(false);

    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("seed") => {
            let Some(email) = args.get(2) else {
                eprintln!("usage: tpt-comms-server seed <email>");
                exit(2)
            };
            match server::seed(&conn, email) {
                Ok(msg) => println!("{msg}"),
                Err(e) => {
                    eprintln!("seed failed: {e}");
                    exit(1)
                }
            }
            return;
        }
        Some("backup") => {
            let Some(dest) = args.get(2) else {
                eprintln!("usage: tpt-comms-server backup <file.sqlite3>");
                exit(2)
            };
            match admin::backup(&conn, Path::new(dest)) {
                Ok(()) => println!("backup written to {dest}"),
                Err(e) => {
                    eprintln!("backup failed: {e}");
                    exit(1)
                }
            }
            return;
        }
        Some("backup-to") => {
            let Some(dir) = args.get(2) else {
                eprintln!("usage: tpt-comms-server backup-to <folder>");
                exit(2)
            };
            let keep: usize = std::env::var("TPT_COMMS_BACKUP_KEEP")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(14);
            match admin::backup_rotating(&conn, Path::new(dir), keep, time::OffsetDateTime::now_utc()) {
                Ok(path) => println!("backup written to {}", path.display()),
                Err(e) => {
                    eprintln!("backup failed: {e}");
                    exit(1)
                }
            }
            return;
        }
        Some("doctor") => {
            let checks = admin::doctor(&conn, &bind_text, &web_dir, &files_root, dev_login);
            let mut failed = false;
            for c in &checks {
                let tag = match c.level {
                    admin::Level::Ok => "[ok]  ",
                    admin::Level::Warn => "[warn]",
                    admin::Level::Fail => "[FAIL]",
                };
                failed |= c.level == admin::Level::Fail;
                println!("{tag} {}", c.text);
            }
            exit(if failed { 1 } else { 0 })
        }
        _ => {}
    }

    let requested: SocketAddr = bind_text.parse().unwrap_or_else(|e| {
        eprintln!("TPT_COMMS_BIND {bind_text} is not an address: {e}");
        exit(1)
    });
    let addr = bind::check_bind_addr(requested).unwrap_or_else(|e| {
        eprintln!("{e}");
        exit(1)
    });

    if dev_login {
        tracing::warn!("dev login is enabled (TPT_COMMS_DEV_LOGIN=1). Do not use this in production.");
    }

    // Invite email: an SMTP relay on the mesh if TPT_COMMS_SMTP is set, otherwise an outbox folder.
    let mail_from = std::env::var("TPT_COMMS_MAIL_FROM").unwrap_or_else(|_| "tpt-comms@localhost".into());
    let mailer = match std::env::var("TPT_COMMS_SMTP") {
        Ok(addr) if !addr.trim().is_empty() => mail::Mailer::Smtp { addr: addr.trim().into(), from: mail_from },
        _ => mail::Mailer::Outbox { dir: files_root.join("outbox"), from: mail_from },
    };
    tracing::info!("invite email delivery: {}", mailer.label());
    let public_url = std::env::var("TPT_COMMS_PUBLIC_URL").unwrap_or_else(|_| format!("http://{addr}"));

    let settings = server::AppSettings {
        web_dir,
        files_root,
        dev_login,
        mailer: Arc::new(mailer),
        public_url,
    };
    let routes = server::app(
        Arc::new(Mutex::new(conn)),
        Arc::new(chat::Hub::new()),
        Arc::new(presence::Presence::new()),
        settings,
    );
    tracing::info!("tpt-comms-server listening on http://{addr}");
    warp::serve(routes).run(addr).await;
}
