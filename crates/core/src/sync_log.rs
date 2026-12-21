//! Reads and writes the save sync log `<data dir>/steamshelve/run.log`.
//!
//! One line per entry: `<RFC 3339 time> <LEVEL> <sync-id or -> <message>`. Lines in
//! other formats read as information without a sync ID.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use jiff::Timestamp;

/// Log files larger than this are cleared before writing.
const MAX_LOG_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Info,
    Warning,
    Error,
}

impl Level {
    fn as_str(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warning => "WARN",
            Self::Error => "ERROR",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "INFO" => Some(Self::Info),
            "WARN" => Some(Self::Warning),
            "ERROR" => Some(Self::Error),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// `None` when the line has no readable time.
    pub time: Option<Timestamp>,
    pub level: Level,
    pub sync_id: Option<String>,
    pub message: String,
}

/// Returns the log file in `data_dir`.
pub fn log_path(data_dir: &Path) -> PathBuf {
    data_dir.join("run.log")
}

/// Appends an entry to the log in `data_dir`. Clears the file first when it is larger
/// than 1 MiB. Ignores write errors: a missing log must not stop a sync or a game.
pub fn append(data_dir: &Path, level: Level, sync_id: Option<&str>, message: &str) {
    let path = log_path(data_dir);
    let _ = fs::create_dir_all(data_dir);
    if fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG_BYTES) {
        let _ = fs::remove_file(&path);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let line = format_line(Timestamp::now(), level, sync_id, message);
        let _ = writeln!(file, "{line}");
    }
}

fn format_line(time: Timestamp, level: Level, sync_id: Option<&str>, message: &str) -> String {
    let message = message.replace(['\r', '\n'], " ");
    format!(
        "{time} {} {} {message}",
        level.as_str(),
        sync_id.unwrap_or("-")
    )
}

/// Returns the entries of the log in `data_dir`, oldest first; empty when there is no log.
pub fn read(data_dir: &Path) -> Vec<Entry> {
    fs::read_to_string(log_path(data_dir))
        .map(|text| text.lines().filter_map(parse_line).collect())
        .unwrap_or_default()
}

fn parse_line(line: &str) -> Option<Entry> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let (time, rest) = line.split_once(' ').unwrap_or((line, ""));
    let time = time.parse::<Timestamp>().ok();
    let mut parts = rest.splitn(3, ' ');
    if let (Some(level), Some(id), Some(message)) = (
        parts.next().and_then(Level::parse),
        parts.next(),
        parts.next(),
    ) {
        return Some(Entry {
            time,
            level,
            sync_id: (id != "-").then(|| id.to_owned()),
            message: message.to_owned(),
        });
    }
    Some(Entry {
        time,
        level: Level::Info,
        sync_id: None,
        message: if time.is_some() { rest } else { line }.to_owned(),
    })
}

/// Returns the time of the newest entry the user has seen, from `data_dir`.
pub fn seen(data_dir: &Path) -> Option<Timestamp> {
    fs::read_to_string(data_dir.join("run.log.seen"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Stores `time` as the newest entry the user has seen. Ignores write errors.
pub fn mark_seen(data_dir: &Path, time: Timestamp) {
    let _ = fs::create_dir_all(data_dir);
    let _ = fs::write(data_dir.join("run.log.seen"), time.to_string());
}

/// Returns the warnings and errors in `entries` newer than `seen`.
pub fn unseen_problems(entries: &[Entry], seen: Option<Timestamp>) -> Vec<&Entry> {
    entries
        .iter()
        .filter(|e| e.level >= Level::Warning)
        .filter(|e| match (e.time, seen) {
            (Some(time), Some(seen)) => time > seen,
            (_, None) => true,
            (None, Some(_)) => false,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_round_trip() {
        let time: Timestamp = "2026-10-31T11:30:46.397Z".parse().unwrap();
        let line = format_line(time, Level::Warning, Some("cuphead"), "upload\nqueued");
        assert_eq!(
            parse_line(&line),
            Some(Entry {
                time: Some(time),
                level: Level::Warning,
                sync_id: Some("cuphead".into()),
                message: "upload queued".into(),
            })
        );
        let line = format_line(time, Level::Info, None, "rclone: notice");
        assert_eq!(parse_line(&line).unwrap().sync_id, None);
    }

    #[test]
    fn old_lines_read_as_information() {
        let entry =
            parse_line("2026-10-31T11:30:46Z scourgebringer: before the game: Synced").unwrap();
        assert_eq!(entry.level, Level::Info);
        assert_eq!(entry.message, "scourgebringer: before the game: Synced");
        assert!(entry.time.is_some());
        assert_eq!(parse_line("garbage").unwrap().message, "garbage");
        assert_eq!(parse_line("  "), None);
    }

    #[test]
    fn unseen_problems_are_newer_warnings_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        append(dir.path(), Level::Info, Some("a"), "synced");
        append(dir.path(), Level::Error, Some("a"), "failed");
        let entries = read(dir.path());
        assert_eq!(entries.len(), 2);
        assert_eq!(unseen_problems(&entries, None).len(), 1);
        mark_seen(dir.path(), entries[1].time.unwrap());
        let seen = seen(dir.path());
        assert_eq!(seen, entries[1].time);
        assert!(unseen_problems(&entries, seen).is_empty());
    }
}
