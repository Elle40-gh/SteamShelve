//! Loads, edits, backs up and writes `userdata/<id>/config/shortcuts.vdf`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::vdf_binary::{self, Object, ParseError, Value};

/// Number of timestamped backups kept next to `shortcuts.vdf`.
pub const BACKUPS_KEPT: usize = 10;

const ROOT_KEY: &str = "shortcuts";

#[derive(Debug, thiserror::Error)]
pub enum ShortcutsError {
    #[error("cannot read {}: {source}", path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot write {}: {source}", path.display())]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot parse {}: {source}", path.display())]
    Parse { path: PathBuf, source: ParseError },
    #[error("{} has no `shortcuts` object", path.display())]
    MissingRoot { path: PathBuf },
}

/// Returns the path of a user's `shortcuts.vdf`.
pub fn shortcuts_path(steam_root: &Path, account_id: u32) -> PathBuf {
    steam_root
        .join("userdata")
        .join(account_id.to_string())
        .join("config")
        .join("shortcuts.vdf")
}

/// Returns the app ID Steam derives for a shortcut: CRC32 of the quoted exe followed by
/// the name, with the top bit set. Steam assigns its own IDs to shortcuts it creates, so
/// use this only for new entries; existing entries keep their stored `appid`.
pub fn shortcut_app_id(quoted_exe: &str, name: &str) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(quoted_exe.as_bytes());
    hasher.update(name.as_bytes());
    hasher.finalize() | 0x8000_0000
}

/// Returns `path` wrapped in double quotes, as Steam stores `exe` and `StartDir`.
pub fn quote(path: &Path) -> String {
    format!("\"{}\"", path.display())
}

/// Returns `s` without one pair of surrounding double quotes. Steam quotes `exe` but
/// leaves `StartDir` unquoted in shortcuts it creates.
pub fn unquote(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s)
}

/// One entry of `shortcuts.vdf`, borrowed from the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortcut<'a> {
    /// The entry's key under `shortcuts` (`"0"`, `"1"`, ...); valid until the file is
    /// edited.
    pub key: &'a str,
    /// Unsigned app ID; the file stores the same bits as a signed int32.
    pub app_id: u32,
    pub name: &'a str,
    /// The stored `exe` value, quotes included.
    pub exe: &'a str,
    pub start_dir: &'a str,
    pub icon: &'a str,
    pub launch_options: &'a str,
    /// Unix time of the last launch from Steam; 0 when never played.
    pub last_played: u32,
}

/// A shortcut to append. Paths are stored quoted.
#[derive(Debug, Clone)]
pub struct NewShortcut {
    pub name: String,
    pub exe: PathBuf,
    pub start_dir: PathBuf,
    /// Icon file, or `None` for Steam's default.
    pub icon: Option<PathBuf>,
}

/// The parsed contents of a `shortcuts.vdf`.
#[derive(Debug, Clone, PartialEq)]
pub struct ShortcutsFile {
    root: Object,
}

impl Default for ShortcutsFile {
    fn default() -> Self {
        let mut root = Object::default();
        root.push(ROOT_KEY, Value::Object(Object::default()));
        Self { root }
    }
}

impl ShortcutsFile {
    /// Loads `path`, or returns an empty file if it does not exist.
    pub fn load(path: &Path) -> Result<Self, ShortcutsError> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => {
                return Err(ShortcutsError::Read {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        Self::parse_at(&bytes, path)
    }

    /// Parses `bytes`, naming `path` in errors.
    fn parse_at(bytes: &[u8], path: &Path) -> Result<Self, ShortcutsError> {
        Self::parse(bytes).map_err(|err| match err {
            ShortcutsError::Parse { source, .. } => ShortcutsError::Parse {
                path: path.to_path_buf(),
                source,
            },
            ShortcutsError::MissingRoot { .. } => ShortcutsError::MissingRoot {
                path: path.to_path_buf(),
            },
            other => other,
        })
    }

    /// Loads `path` and returns it with the bytes read; a missing file gives an empty file
    /// and no bytes.
    pub fn load_with_bytes(path: &Path) -> Result<(Self, Vec<u8>), ShortcutsError> {
        let bytes = read_bytes(path)?;
        if bytes.is_empty() {
            return Ok((Self::default(), bytes));
        }
        Ok((Self::parse_at(&bytes, path)?, bytes))
    }

    /// Parses the bytes of a `shortcuts.vdf`.
    pub fn parse(bytes: &[u8]) -> Result<Self, ShortcutsError> {
        let root = vdf_binary::parse(bytes).map_err(|source| ShortcutsError::Parse {
            path: PathBuf::new(),
            source,
        })?;
        if root.get_obj(ROOT_KEY).is_none() {
            return Err(ShortcutsError::MissingRoot {
                path: PathBuf::new(),
            });
        }
        Ok(Self { root })
    }

    /// Returns the file's bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        vdf_binary::write(&self.root)
    }

    fn entries(&self) -> &Object {
        self.root.get_obj(ROOT_KEY).expect("checked in parse")
    }

    fn entries_mut(&mut self) -> &mut Object {
        match self.root.get_mut(ROOT_KEY) {
            Some(Value::Object(o)) => o,
            _ => unreachable!("checked in parse"),
        }
    }

    /// Returns every entry that is an object. Missing fields read as empty.
    pub fn shortcuts(&self) -> Vec<Shortcut<'_>> {
        self.entries()
            .0
            .iter()
            .filter_map(|(key, value)| match value {
                Value::Object(entry) => Some((key, entry)),
                _ => None,
            })
            .map(|(key, entry)| {
                let int = |field: &str| match entry.get(field) {
                    Some(Value::Int32(n)) => Some(*n as u32),
                    _ => None,
                };
                let name = entry.get_str("appname").unwrap_or_default();
                let exe = entry.get_str("exe").unwrap_or_default();
                Shortcut {
                    key,
                    // Entries written by older tools may lack `appid`; they use the ID
                    // computed from `exe` and the name.
                    app_id: int("appid").unwrap_or_else(|| shortcut_app_id(exe, name)),
                    name,
                    exe,
                    start_dir: entry.get_str("StartDir").unwrap_or_default(),
                    icon: entry.get_str("icon").unwrap_or_default(),
                    launch_options: entry.get_str("LaunchOptions").unwrap_or_default(),
                    last_played: int("LastPlayTime").unwrap_or(0),
                }
            })
            .collect()
    }

    /// Sets string `field` of the entry `key`, matching the field name case-insensitively
    /// and appending it if missing. Returns false if there is no such entry.
    pub fn set_field(&mut self, key: &str, field: &str, value: &str) -> bool {
        let Some(Value::Object(entry)) = self.entries_mut().get_mut(key) else {
            return false;
        };
        match entry.get_mut(field) {
            Some(slot) => *slot = Value::String(value.to_owned()),
            None => entry.push(field, Value::String(value.to_owned())),
        }
        true
    }

    /// Removes the entry `key` and renumbers the remaining entries `"0"`, `"1"`, ... in
    /// order, as Steam writes them. Returns false if there is no such entry.
    pub fn remove(&mut self, key: &str) -> bool {
        let entries = self.entries_mut();
        let before = entries.0.len();
        entries.0.retain(|(k, _)| k != key);
        if entries.0.len() == before {
            return false;
        }
        for (index, (k, _)) in entries.0.iter_mut().enumerate() {
            *k = index.to_string();
        }
        true
    }

    /// Appends `shortcut` with the keys, order and defaults Steam writes, and returns its
    /// app ID.
    pub fn add(&mut self, shortcut: &NewShortcut) -> u32 {
        let exe = quote(&shortcut.exe);
        let app_id = shortcut_app_id(&exe, &shortcut.name);
        let icon = shortcut
            .icon
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();

        let mut entry = Object::default();
        entry.push("appid", Value::Int32(app_id as i32));
        entry.push("appname", Value::String(shortcut.name.clone()));
        entry.push("exe", Value::String(exe));
        entry.push("StartDir", Value::String(quote(&shortcut.start_dir)));
        entry.push("icon", Value::String(icon));
        entry.push("ShortcutPath", Value::String(String::new()));
        entry.push("LaunchOptions", Value::String(String::new()));
        entry.push("IsHidden", Value::Int32(0));
        entry.push("AllowDesktopConfig", Value::Int32(1));
        entry.push("AllowOverlay", Value::Int32(1));
        entry.push("OpenVR", Value::Int32(0));
        entry.push("Devkit", Value::Int32(0));
        entry.push("DevkitGameID", Value::String(String::new()));
        entry.push("DevkitOverrideAppID", Value::Int32(0));
        entry.push("LastPlayTime", Value::Int32(0));
        entry.push("FlatpakAppID", Value::String(String::new()));
        entry.push("sortas", Value::String(String::new()));
        entry.push("tags", Value::Object(Object::default()));

        let entries = self.entries_mut();
        let next_key = entries
            .0
            .iter()
            .filter_map(|(k, _)| k.parse::<u32>().ok())
            .max()
            .map_or(0, |n| n + 1);
        entries.push(next_key.to_string(), Value::Object(entry));
        app_id
    }

    /// Backs up the existing file at `path`, then replaces it atomically with this
    /// file's contents. Returns the backup path, or `None` if there was no file.
    /// Steam must not be running: it rewrites `shortcuts.vdf` on exit.
    pub fn save(&self, path: &Path) -> Result<Option<PathBuf>, ShortcutsError> {
        let write_err = |path: &Path| {
            let path = path.to_path_buf();
            move |source| ShortcutsError::Write { path, source }
        };
        let dir = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(dir).map_err(write_err(dir))?;

        let backup = if path.exists() {
            let backup = backup_path(path);
            fs::copy(path, &backup).map_err(write_err(&backup))?;
            prune_backups(path, BACKUPS_KEPT).map_err(write_err(dir))?;
            Some(backup)
        } else {
            None
        };

        let tmp = path.with_extension("vdf.steamshelve-tmp");
        let result = (|| {
            let mut file = fs::File::create(&tmp)?;
            file.write_all(&self.to_bytes())?;
            file.sync_all()?;
            fs::rename(&tmp, path)
        })();
        if let Err(source) = result {
            let _ = fs::remove_file(&tmp);
            return Err(ShortcutsError::Write {
                path: path.to_path_buf(),
                source,
            });
        }
        Ok(backup)
    }
}

/// Returns the bytes of `path`, or no bytes if it does not exist.
pub fn read_bytes(path: &Path) -> Result<Vec<u8>, ShortcutsError> {
    match fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(source) => Err(ShortcutsError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Returns an unused `<file>.<YYYYmmdd-HHMMSS-mmm>[-n].bak` path next to `path`.
fn backup_path(path: &Path) -> PathBuf {
    let stamp = jiff::Zoned::now().strftime("%Y%m%d-%H%M%S-%3f").to_string();
    let file_name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut candidate = path.with_file_name(format!("{file_name}.{stamp}.bak"));
    let mut n = 1;
    while candidate.exists() {
        candidate = path.with_file_name(format!("{file_name}.{stamp}-{n}.bak"));
        n += 1;
    }
    candidate
}

/// Returns the backups of `path`, oldest first. Ignores files whose name has no backup
/// stamp, so pruning never deletes them.
pub fn backup_files(path: &Path) -> std::io::Result<Vec<PathBuf>> {
    let Some(dir) = path.parent() else {
        return Ok(Vec::new());
    };
    let prefix = format!(
        "{}.",
        path.file_name().unwrap_or_default().to_string_lossy()
    );
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut backups: Vec<((String, u32), PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?;
            let (stamp, n) = split_stamp(name.strip_prefix(&prefix)?.strip_suffix(".bak")?)?;
            Some(((stamp.to_owned(), n), p))
        })
        .collect();
    backups.sort();
    Ok(backups.into_iter().map(|(_, p)| p).collect())
}

/// Length of a backup stamp, `YYYYmmdd-HHMMSS-mmm`.
const STAMP_LEN: usize = 19;

/// Splits a backup stamp `YYYYmmdd-HHMMSS-mmm[-n]` into the stamp and `n` (0 without
/// a suffix). Returns `None` for text that is not a stamp. `(stamp, n)` sorts by time.
pub(crate) fn split_stamp(text: &str) -> Option<(&str, u32)> {
    let stamp = text.get(..STAMP_LEN)?;
    let digits = stamp.bytes().enumerate().all(|(i, b)| {
        if i == 8 || i == 15 {
            b == b'-'
        } else {
            b.is_ascii_digit()
        }
    });
    if !digits {
        return None;
    }
    match &text[STAMP_LEN..] {
        "" => Some((stamp, 0)),
        rest => Some((stamp, rest.strip_prefix('-')?.parse().ok()?)),
    }
}

/// Deletes the oldest backups of `path` beyond `keep`.
fn prune_backups(path: &Path, keep: usize) -> std::io::Result<()> {
    let backups = backup_files(path)?;
    let excess = backups.len().saturating_sub(keep);
    for old in &backups[..excess] {
        fs::remove_file(old)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn private_fixture() -> Option<Vec<u8>> {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures-private/shortcuts.vdf");
        fs::read(path).ok()
    }

    fn new_shortcut() -> NewShortcut {
        NewShortcut {
            name: "Hollow Knight".into(),
            exe: "/games/Hollow Knight/hollow_knight.x86_64".into(),
            start_dir: "/games/Hollow Knight".into(),
            icon: None,
        }
    }

    #[test]
    fn app_id_matches_reference_value() {
        assert_eq!(
            shortcut_app_id(
                "\"/games/Hollow Knight/hollow_knight.x86_64\"",
                "Hollow Knight"
            ),
            3_615_691_643
        );
    }

    #[test]
    fn unquote_strips_one_pair_of_quotes_only() {
        assert_eq!(unquote("\"/a b\""), "/a b");
        assert_eq!(unquote("/a b"), "/a b");
        assert_eq!(unquote("\"/a"), "\"/a");
    }

    #[test]
    fn private_fixture_round_trips_byte_for_byte() {
        let Some(bytes) = private_fixture() else {
            eprintln!("skipped: fixtures-private/shortcuts.vdf not present");
            return;
        };
        let file = ShortcutsFile::parse(&bytes).unwrap();
        assert!(!file.shortcuts().is_empty());
        assert_eq!(file.to_bytes(), bytes);
    }

    #[test]
    fn add_to_private_fixture_keeps_existing_bytes() {
        let Some(bytes) = private_fixture() else {
            eprintln!("skipped: fixtures-private/shortcuts.vdf not present");
            return;
        };
        let mut file = ShortcutsFile::parse(&bytes).unwrap();
        let before = file.shortcuts().len();
        file.add(&new_shortcut());
        let out = file.to_bytes();
        // The new entry goes before the two closing end bytes.
        assert_eq!(out[..bytes.len() - 2], bytes[..bytes.len() - 2]);
        assert_eq!(&out[out.len() - 2..], [0x08, 0x08]);
        assert_eq!(
            ShortcutsFile::parse(&out).unwrap().shortcuts().len(),
            before + 1
        );
    }

    #[test]
    fn add_writes_quoted_paths_and_computed_app_id() {
        let mut file = ShortcutsFile::default();
        let app_id = file.add(&new_shortcut());
        let file = ShortcutsFile::parse(&file.to_bytes()).unwrap();
        assert_eq!(
            file.shortcuts(),
            vec![Shortcut {
                key: "0",
                launch_options: "",
                last_played: 0,
                app_id,
                name: "Hollow Knight",
                exe: "\"/games/Hollow Knight/hollow_knight.x86_64\"",
                start_dir: "\"/games/Hollow Knight\"",
                icon: "",
            }]
        );
        assert_eq!(app_id, 3_615_691_643);
    }

    #[test]
    fn add_uses_the_next_numeric_key() {
        let mut file = ShortcutsFile::default();
        file.add(&new_shortcut());
        file.add(&new_shortcut());
        let keys: Vec<_> = file.entries().0.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["0", "1"]);
    }

    #[test]
    fn set_field_and_remove_edit_entries_and_renumber() {
        let mut file = ShortcutsFile::default();
        let first = file.add(&new_shortcut());
        file.add(&new_shortcut());
        file.add(&new_shortcut());

        assert!(file.set_field("1", "appname", "Renamed"));
        assert!(file.set_field("1", "LaunchOptions", "-fullscreen"));
        assert!(!file.set_field("9", "appname", "x"));
        assert!(file.remove("0"));
        assert!(!file.remove("5"));

        let file = ShortcutsFile::parse(&file.to_bytes()).unwrap();
        let shortcuts = file.shortcuts();
        assert_eq!(shortcuts[0].key, "0");
        assert_eq!(shortcuts[0].name, "Renamed");
        assert_eq!(shortcuts[0].launch_options, "-fullscreen");
        assert_eq!(shortcuts[0].app_id, first);
    }

    #[test]
    fn load_missing_file_returns_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = ShortcutsFile::load(&dir.path().join("shortcuts.vdf")).unwrap();
        assert!(file.shortcuts().is_empty());
    }

    #[test]
    fn parse_rejects_a_document_without_shortcuts_root() {
        let mut root = Object::default();
        root.push("other", Value::Object(Object::default()));
        assert!(matches!(
            ShortcutsFile::parse(&vdf_binary::write(&root)),
            Err(ShortcutsError::MissingRoot { .. })
        ));
    }

    #[test]
    fn save_creates_file_without_backup_then_backs_up_on_replace() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config/shortcuts.vdf");
        let mut file = ShortcutsFile::default();

        assert_eq!(file.save(&path).unwrap(), None);
        let first = fs::read(&path).unwrap();

        file.add(&new_shortcut());
        let backup = file.save(&path).unwrap().expect("backup made");
        assert_eq!(fs::read(&backup).unwrap(), first);
        assert_eq!(ShortcutsFile::load(&path).unwrap(), file);
        assert!(!path.with_extension("vdf.steamshelve-tmp").exists());
    }

    #[test]
    fn save_keeps_only_the_newest_backups() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shortcuts.vdf");
        let file = ShortcutsFile::default();
        for _ in 0..BACKUPS_KEPT + 3 {
            file.save(&path).unwrap();
        }
        let backups = fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".bak")
            })
            .count();
        assert_eq!(backups, BACKUPS_KEPT);
    }

    #[test]
    fn backups_in_the_same_millisecond_sort_by_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shortcuts.vdf");
        for name in ["123-10", "123-2", "123", "123-1", "122"] {
            let file = format!("shortcuts.vdf.20261025-140200-{name}.bak");
            fs::write(dir.path().join(file), "").unwrap();
        }
        let names: Vec<String> = backup_files(&path)
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        let stamps: Vec<&str> = names
            .iter()
            .map(|n| &n["shortcuts.vdf.20261025-140200-".len()..n.len() - ".bak".len()])
            .collect();
        assert_eq!(stamps, ["122", "123", "123-1", "123-2", "123-10"]);
    }

    #[test]
    fn an_entry_without_appid_gets_the_computed_id() {
        let mut file = ShortcutsFile::default();
        let id = file.add(&NewShortcut {
            name: "Game".into(),
            exe: "/games/game.exe".into(),
            start_dir: "/games".into(),
            icon: None,
        });
        if let Some(Value::Object(entry)) = file.entries_mut().get_mut("0") {
            entry.0.retain(|(k, _)| !k.eq_ignore_ascii_case("appid"));
        }
        assert_eq!(file.shortcuts()[0].app_id, id);
    }

    #[test]
    fn files_without_a_stamp_are_not_backups() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shortcuts.vdf");
        for name in [
            "shortcuts.vdf.bak",
            "shortcuts.vdf.mine.bak",
            "shortcuts.vdf.20261025-140200-1x.bak",
        ] {
            fs::write(dir.path().join(name), "").unwrap();
        }
        fs::write(dir.path().join("shortcuts.vdf.20261025-140200-123.bak"), "").unwrap();
        assert_eq!(backup_files(&path).unwrap().len(), 1);
        assert_eq!(
            split_stamp("20261025-140200-123-4"),
            Some(("20261025-140200-123", 4))
        );
        assert_eq!(split_stamp("20261025-140200-123-"), None);
    }
}
