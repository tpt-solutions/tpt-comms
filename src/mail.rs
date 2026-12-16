//! Invite email delivery (the internal version of the tpt-swarm mailer, see decisions.md).
//!
//! Two ways to send, chosen at start-up:
//! - `Smtp`: a relay on the mesh (TPT_COMMS_SMTP=host:port). Plain SMTP with no TLS,
//!   relying on the WireGuard mesh for transport. No TLS, no AUTH: the relay must only
//!   accept mail from mesh addresses.
//! - `Outbox`: when no relay is set, each message is written to a .eml file in a folder.
//!   Nothing leaves the machine. The file holds a live invite link, so the folder must be private.
//!
//! Messages are built here, not with a crate. Header values may not contain CR or LF,
//! and body lines are dot-stuffed as SMTP requires.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;
use time::format_description::well_known::Rfc2822;
use time::OffsetDateTime;

const TIMEOUT: Duration = Duration::from_secs(10);

pub enum Mailer {
    Outbox { dir: PathBuf, from: String },
    Smtp { addr: String, from: String },
}

impl Mailer {
    /// Short name used in API replies and logs: "outbox" or "smtp".
    pub fn label(&self) -> &'static str {
        match self {
            Mailer::Outbox { .. } => "outbox",
            Mailer::Smtp { .. } => "smtp",
        }
    }

    /// Sends one plain-text message. Errors are text for the log; they never include the body.
    pub fn send(&self, to: &str, subject: &str, body: &str) -> Result<(), String> {
        let from = match self {
            Mailer::Outbox { from, .. } | Mailer::Smtp { from, .. } => from,
        };
        check_address(from)?;
        check_address(to)?;
        check_header("subject", subject)?;
        let date = OffsetDateTime::now_utc().format(&Rfc2822).map_err(|e| e.to_string())?;
        let message = build_message(from, to, subject, &date, body);
        match self {
            Mailer::Outbox { dir, .. } => {
                fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                let name = format!("{}-{}.eml", crate::admin::stamp(OffsetDateTime::now_utc()), uuid::Uuid::new_v4());
                fs::write(dir.join(name), message).map_err(|e| e.to_string())
            }
            Mailer::Smtp { addr, .. } => smtp_send(addr, from, to, &message),
        }
    }
}

/// Addresses go into SMTP commands and headers, so they may not contain spaces or brackets.
fn check_address(addr: &str) -> Result<(), String> {
    if addr.is_empty() || addr.chars().any(|c| c.is_control() || c.is_whitespace() || c == '<' || c == '>') {
        return Err("invalid mail address".into());
    }
    Ok(())
}

fn check_header(name: &str, value: &str) -> Result<(), String> {
    if value.is_empty() || value.chars().any(|c| c.is_control()) {
        return Err(format!("invalid mail {name}"));
    }
    Ok(())
}

fn build_message(from: &str, to: &str, subject: &str, date: &str, body: &str) -> String {
    let mut out = format!(
        "From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nDate: {date}\r\n\
         MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n"
    );
    for line in body.trim_end_matches('\n').replace("\r\n", "\n").split('\n') {
        out.push_str(line);
        out.push_str("\r\n");
    }
    out
}

/// Doubles a leading dot on every line and ends the data with ".".
fn dot_stuff(message: &str) -> String {
    let mut out = String::with_capacity(message.len() + 8);
    for line in message.trim_end_matches("\r\n").split("\r\n") {
        if line.starts_with('.') {
            out.push('.');
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str(".\r\n");
    out
}

fn io_err(e: std::io::Error) -> String {
    format!("smtp io: {e}")
}

/// Reads one reply, including continuation lines ("250-..."). Returns the code and the text.
fn read_reply(reader: &mut impl BufRead) -> Result<(u16, String), String> {
    let mut text = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).map_err(io_err)? == 0 {
            return Err("smtp: connection closed".into());
        }
        let line = line.trim_end().to_string();
        let code: u16 = line
            .get(0..3)
            .and_then(|c| c.parse().ok())
            .ok_or_else(|| format!("smtp: bad reply: {line}"))?;
        text.push_str(&line);
        text.push('\n');
        if line.as_bytes().get(3) != Some(&b'-') {
            return Ok((code, text));
        }
    }
}

fn command(writer: &mut TcpStream, reader: &mut impl BufRead, line: &str, expected: u16) -> Result<(), String> {
    writer.write_all(format!("{line}\r\n").as_bytes()).map_err(io_err)?;
    let (code, text) = read_reply(reader)?;
    if code == expected {
        Ok(())
    } else {
        Err(format!("smtp: expected {expected} after {}, got: {text}", line.split(' ').next().unwrap_or("")))
    }
}

fn smtp_send(addr: &str, from: &str, to: &str, message: &str) -> Result<(), String> {
    let mut writer = TcpStream::connect(addr).map_err(|e| format!("smtp connect {addr}: {e}"))?;
    writer.set_read_timeout(Some(TIMEOUT)).map_err(io_err)?;
    writer.set_write_timeout(Some(TIMEOUT)).map_err(io_err)?;
    let mut reader = BufReader::new(writer.try_clone().map_err(io_err)?);

    let (code, text) = read_reply(&mut reader)?;
    if code != 220 {
        return Err(format!("smtp: expected 220 greeting, got: {text}"));
    }
    command(&mut writer, &mut reader, "EHLO tpt-comms", 250)?;
    command(&mut writer, &mut reader, &format!("MAIL FROM:<{from}>"), 250)?;
    command(&mut writer, &mut reader, &format!("RCPT TO:<{to}>"), 250)?;
    command(&mut writer, &mut reader, "DATA", 354)?;
    writer.write_all(dot_stuff(message).as_bytes()).map_err(io_err)?;
    let (code, text) = read_reply(&mut reader)?;
    if code != 250 {
        return Err(format!("smtp: message not accepted: {text}"));
    }
    // The message is already accepted. A failed QUIT does not undo that.
    let _ = command(&mut writer, &mut reader, "QUIT", 221);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("tpt-mail-{tag}-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn outbox_writes_one_eml_file_with_the_link() {
        let dir = temp_dir("outbox");
        let mailer = Mailer::Outbox { dir: dir.clone(), from: "tpt-comms@localhost".into() };
        mailer
            .send("new@tpt.local", "Your invitation", "Open http://10.0.0.5:8080/?invite=abc123 once.\n")
            .unwrap();

        let files: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(files.len(), 1);
        assert!(files[0].extension().is_some_and(|e| e == "eml"));
        let text = fs::read_to_string(&files[0]).unwrap();
        assert!(text.contains("To: new@tpt.local\r\n"));
        assert!(text.contains("Subject: Your invitation\r\n"));
        assert!(text.contains("?invite=abc123 once.\r\n"));
        assert_eq!(mailer.label(), "outbox");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn smtp_dialogue_is_correct_and_leading_dots_are_stuffed() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut out = stream;
            out.write_all(b"220 test ready\r\n").unwrap();
            let mut commands = Vec::new();
            let mut data = Vec::new();
            let mut in_data = false;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                let line = line.trim_end().to_string();
                if in_data {
                    if line == "." {
                        in_data = false;
                        out.write_all(b"250 queued\r\n").unwrap();
                    } else {
                        data.push(line);
                    }
                    continue;
                }
                commands.push(line.clone());
                let reply: &[u8] = match line.split(' ').next().unwrap_or("") {
                    "EHLO" => b"250-test\r\n250 SIZE 1000\r\n",
                    "MAIL" | "RCPT" => b"250 ok\r\n",
                    "DATA" => {
                        in_data = true;
                        b"354 go ahead\r\n"
                    }
                    "QUIT" => {
                        out.write_all(b"221 bye\r\n").unwrap();
                        break;
                    }
                    _ => b"500 unknown\r\n",
                };
                out.write_all(reply).unwrap();
            }
            (commands, data)
        });

        let mailer = Mailer::Smtp { addr, from: "tpt-comms@localhost".into() };
        mailer
            .send("new@tpt.local", "Your invitation", ".starts with a dot\nlink: /?invite=xyz\n")
            .unwrap();
        let (commands, data) = server.join().unwrap();

        assert!(commands[0].starts_with("EHLO "));
        assert_eq!(commands[1], "MAIL FROM:<tpt-comms@localhost>");
        assert_eq!(commands[2], "RCPT TO:<new@tpt.local>");
        assert_eq!(commands[3], "DATA");
        assert_eq!(commands[4], "QUIT");
        assert!(data.iter().any(|l| l == "..starts with a dot"));
        assert!(data.iter().any(|l| l == "link: /?invite=xyz"));
        assert!(data.iter().any(|l| l.starts_with("To: new@tpt.local")));
        assert_eq!(mailer.label(), "smtp");
    }

    #[test]
    fn header_injection_is_refused() {
        let mailer = Mailer::Outbox { dir: temp_dir("refused"), from: "tpt-comms@localhost".into() };
        assert!(mailer.send("a@tpt.local\r\nBcc: x@evil.test", "Subject", "body").is_err());
        assert!(mailer.send("a@tpt.local", "Hi\nBcc: x@evil.test", "body").is_err());
        assert!(mailer.send("a@tpt.local> RCPT TO:<x", "Subject", "body").is_err());
    }
}
