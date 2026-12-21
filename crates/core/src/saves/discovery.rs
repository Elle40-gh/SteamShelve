//! Finds save candidates within the game's folders and the user's data folders.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use super::{Folders, Platform};
use crate::plan::{normalize_name, path_key};

const MAX_ENTRIES: usize = 20_000;
const MAX_DEPTH: usize = 6;
const MAX_RESULTS: usize = 50;

#[derive(Debug, Clone)]
pub struct Location {
    pub label: &'static str,
    pub path: PathBuf,
}

/// Returns the game's root folder and common save locations on this platform, in search
/// order. The Windows user folder comes last because it contains the others.
pub fn locations(folders: &Folders) -> Vec<Location> {
    let linux = folders.platform == Platform::Linux;
    let documents = if linux {
        Some(folders.home.join("Documents"))
    } else {
        folders.win_documents.clone()
    };
    let local_low = folders
        .win_local_app_data
        .as_ref()
        .map(|local| local.with_file_name("LocalLow"));
    let mut list = vec![
        ("Game folder", Some(game_root(&folders.base))),
        ("Saved Games", Some(folders.home.join("Saved Games"))),
        ("Documents", documents),
    ];
    if linux {
        list.extend([
            ("Config", folders.xdg_config.clone()),
            ("Data", folders.xdg_data.clone()),
        ]);
    } else {
        list.extend([
            ("AppData Roaming", folders.win_app_data.clone()),
            ("AppData LocalLow", local_low),
            ("AppData Local", folders.win_local_app_data.clone()),
            ("ProgramData", folders.win_program_data.clone()),
            ("Windows folders", Some(folders.home.clone())),
        ]);
    }
    list.into_iter()
        .filter_map(|(label, path)| Some(Location { label, path: path? }))
        .collect()
}

/// Returns a folder-picker start path, using the game's folder when a prefix is missing.
pub fn browse_start(path: &Path, fallback: &Path) -> PathBuf {
    if path.is_dir() {
        return path.to_path_buf();
    }
    if fallback.is_dir() {
        return fallback.to_path_buf();
    }
    path.ancestors()
        .find(|p| p.is_dir())
        .unwrap_or(Path::new("."))
        .to_path_buf()
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub path: PathBuf,
    pub files: usize,
    pub modified: Option<SystemTime>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub candidates: Vec<Candidate>,
    pub limited: bool,
    pub canceled: bool,
    pub unreadable: usize,
}

struct File {
    path: PathBuf,
    modified: Option<SystemTime>,
}

struct Scan<'a> {
    cancel: &'a AtomicBool,
    follow_roots: bool,
    since: Option<SystemTime>,
    names: Vec<String>,
    visited: HashSet<String>,
    candidates: BTreeSet<PathBuf>,
    files: Vec<File>,
    entries: usize,
    report: Report,
}

impl Scan<'_> {
    /// Returns true when the search was canceled or the current location used its entries.
    fn stopped(&mut self) -> bool {
        self.report.canceled |= self.cancel.load(Ordering::Relaxed);
        self.report.limited |= self.entries >= MAX_ENTRIES;
        self.report.canceled || self.entries >= MAX_ENTRIES
    }

    fn walk(&mut self, dir: &Path, root: &Path, depth: usize, game_folder: bool) {
        if self.stopped() {
            return;
        }
        // Links inside a Proton prefix lead into the host's home folders; do not follow
        // them. Never recurse through links below a location.
        let meta = if depth == 0 && self.follow_roots {
            fs::metadata(dir)
        } else {
            fs::symlink_metadata(dir)
        };
        let Ok(meta) = meta else {
            return;
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return;
        }
        let key = path_key(dir);
        if !self.visited.insert(key) {
            return;
        }
        if depth > 0 && self.since.is_none() {
            let name = normalize_name(&dir.file_name().unwrap_or_default().to_string_lossy());
            if self.names.iter().any(|n| name.contains(n))
                || (game_folder
                    && ["save", "saves", "savedata", "savegames", "savedgames"]
                        .contains(&name.as_str()))
            {
                self.candidates.insert(dir.to_path_buf());
            }
        }
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(_) => {
                self.report.unreadable += 1;
                return;
            }
        };
        for entry in entries {
            if self.stopped() {
                break;
            }
            self.entries += 1;
            let entry = match entry {
                Ok(e) => e,
                Err(_) => {
                    self.report.unreadable += 1;
                    continue;
                }
            };
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                self.report.unreadable += 1;
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if [
                    "cache",
                    "caches",
                    ".cache",
                    "logs",
                    "temp",
                    "tmp",
                    ".git",
                    "node_modules",
                ]
                .contains(&name.as_str())
                {
                    continue;
                }
                if depth < MAX_DEPTH {
                    self.walk(&path, root, depth + 1, game_folder);
                }
            } else if kind.is_file() {
                let modified = entry.metadata().ok().and_then(|m| m.modified().ok());
                if let Some(since) = self.since
                    && modified.is_some_and(|t| t >= since)
                {
                    let parent = path.parent().unwrap_or(root);
                    self.candidates.insert(if parent == root {
                        path.clone()
                    } else {
                        parent.to_path_buf()
                    });
                }
                self.files.push(File { path, modified });
            }
        }
    }
}

/// Returns true for normalized names too short or too common to identify a game.
fn generic(name: &str) -> bool {
    name.len() < 3
        || [
            "game", "games", "bin", "binaries", "win32", "win64", "windows", "x64", "x86",
            "launcher", "start", "run", "app", "play", "main", "setup", "client", "data", "save",
            "saves", "user", "config", "steam", "platform", "shipping", "epic", "gog", "xbox",
        ]
        .contains(&name)
}

/// Returns `base` without its trailing store and build folders, such as `platform/steam`
/// or `Binaries/Win64`. Returns `base` when every name is one of those folders.
pub(crate) fn game_root(base: &Path) -> PathBuf {
    const SUBFOLDERS: [&str; 14] = [
        "bin", "binaries", "win32", "win64", "windows", "x64", "x86", "steam", "platform",
        "shipping", "epic", "gog", "xbox", "launcher",
    ];
    base.ancestors()
        .take_while(|dir| dir.file_name().is_some())
        .find(|dir| {
            let name = normalize_name(&dir.file_name().unwrap().to_string_lossy());
            !SUBFOLDERS.contains(&name.as_str())
        })
        .unwrap_or(base)
        .to_path_buf()
}

/// Returns the names `scan` searches for: the title, the exe name, the game folder's name
/// and its parents' names up to the first specific one, and the Steam app ID from
/// `steam_appid.txt` in the game folder or its `steam_settings` folder.
pub fn search_names(title: &str, base: &Path, exe: &Path) -> Vec<String> {
    let mut names = vec![title.to_owned()];
    names.extend(exe.file_stem().map(|s| s.to_string_lossy().into_owned()));
    for dir in base.ancestors() {
        let Some(name) = dir.file_name() else {
            break;
        };
        let name = name.to_string_lossy().into_owned();
        let specific = !generic(&normalize_name(&name));
        names.push(name);
        if specific {
            break;
        }
    }
    for file in [
        base.join("steam_appid.txt"),
        base.join("steam_settings/steam_appid.txt"),
    ] {
        if let Ok(text) = fs::read_to_string(file) {
            let id = text.trim();
            if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
                names.push(id.to_owned());
            }
        }
    }
    names
}

/// Scans common locations for matching folder names, or files modified since `since`.
/// Reads at most 20,000 entries per location and six directory levels. Returns at most
/// 50 candidates.
pub fn scan(
    folders: &Folders,
    names: &[String],
    since: Option<SystemTime>,
    cancel: &AtomicBool,
) -> Report {
    let mut names: Vec<_> = names
        .iter()
        .map(|s| normalize_name(s))
        .filter(|s| !generic(s))
        .collect();
    names.sort();
    names.dedup();
    let mut scan = Scan {
        cancel,
        follow_roots: folders.platform != Platform::Proton,
        since,
        names,
        visited: HashSet::new(),
        candidates: BTreeSet::new(),
        files: Vec::new(),
        entries: 0,
        report: Report::default(),
    };
    for location in locations(folders) {
        scan.entries = 0;
        scan.walk(
            &location.path,
            &location.path,
            0,
            path_key(&location.path) == path_key(&game_root(&folders.base)),
        );
        if scan.report.canceled {
            break;
        }
    }
    let mut counts: BTreeMap<_, (usize, Option<SystemTime>)> = scan
        .candidates
        .iter()
        .map(|p| (p.clone(), (0, None)))
        .collect();
    for file in &scan.files {
        for path in file.path.ancestors() {
            if let Some((count, modified)) = counts.get_mut(path) {
                *count += 1;
                *modified = (*modified).max(file.modified);
            }
        }
    }
    for (path, (files, modified)) in counts {
        if files > 0 {
            scan.report.candidates.push(Candidate {
                path,
                files,
                modified,
            });
        }
    }
    scan.report.candidates.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    if scan.report.candidates.len() > MAX_RESULTS {
        scan.report.limited = true;
        scan.report.candidates.truncate(MAX_RESULTS);
    }
    scan.report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders(dir: &Path) -> Folders {
        let mut f = Folders::new(
            Platform::Proton,
            dir.join("game"),
            Some(&dir.join("prefix")),
        );
        // Keep every search root inside the fixture on both systems.
        f.win_program_data = Some(dir.join("program-data"));
        f
    }

    #[test]
    fn finds_named_folders_and_reports_their_files() {
        let dir = tempfile::tempdir().unwrap();
        let f = folders(dir.path());
        let path = f
            .win_local_app_data
            .as_ref()
            .unwrap()
            .join("Studio/Hidden Game");
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("save.dat"), "save").unwrap();
        fs::write(path.join("slot2.dat"), "save").unwrap();
        let report = scan(&f, &["HiddenGame".into()], None, &AtomicBool::new(false));
        assert_eq!(report.candidates.len(), 1);
        assert_eq!(report.candidates[0].path, path);
        assert_eq!(report.candidates[0].files, 2);
        assert!(report.candidates[0].modified.is_some());
    }

    #[test]
    fn recent_search_finds_unknown_names_and_supports_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let f = folders(dir.path());
        let path = f.home.join("Saved Games/Unknown");
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("slot.sav"), "save").unwrap();
        let report = scan(
            &f,
            &[],
            Some(SystemTime::UNIX_EPOCH),
            &AtomicBool::new(false),
        );
        assert_eq!(report.candidates[0].path, path);
        let future = SystemTime::now() + std::time::Duration::from_secs(60);
        assert!(
            scan(&f, &[], Some(future), &AtomicBool::new(false))
                .candidates
                .is_empty()
        );
        assert!(scan(&f, &[], None, &AtomicBool::new(true)).canceled);
    }

    #[test]
    fn limits_depth_and_results_and_keeps_searching_other_folders() {
        let dir = tempfile::tempdir().unwrap();
        let f = folders(dir.path());
        let local = f.win_local_app_data.as_ref().unwrap();
        fs::create_dir_all(local.join("a/b/c/d/e/f/g/h")).unwrap();
        let game = local.join("HiddenGame");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join("slot.sav"), "save").unwrap();
        let report = scan(&f, &["HiddenGame".into()], None, &AtomicBool::new(false));
        assert!(!report.limited);
        assert!(report.candidates.iter().any(|c| c.path == game));
        for i in 0..55 {
            let path = local.join(format!("Unknown{i}"));
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("slot.sav"), "save").unwrap();
        }
        let report = scan(
            &f,
            &[],
            Some(SystemTime::UNIX_EPOCH),
            &AtomicBool::new(false),
        );
        assert!(report.limited);
        assert_eq!(report.candidates.len(), MAX_RESULTS);
    }

    #[test]
    fn a_full_location_does_not_stop_the_search_of_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let f = folders(dir.path());
        let local = f.win_local_app_data.as_ref().unwrap();
        fs::create_dir_all(local).unwrap();
        for i in 0..=MAX_ENTRIES {
            fs::write(local.join(i.to_string()), "").unwrap();
        }
        let game = f.base.join("saves");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join("slot.sav"), "save").unwrap();
        let documents = f.win_documents.as_ref().unwrap().join("HiddenGame");
        fs::create_dir_all(&documents).unwrap();
        fs::write(documents.join("slot.sav"), "save").unwrap();
        let report = scan(&f, &["HiddenGame".into()], None, &AtomicBool::new(false));
        assert!(report.limited);
        let paths: Vec<_> = report.candidates.iter().map(|c| &c.path).collect();
        assert!(paths.contains(&&game));
        assert!(paths.contains(&&documents));
    }

    #[test]
    fn search_names_skip_store_folders_and_add_the_app_id() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("Hidden Game/platform/steam");
        fs::create_dir_all(base.join("steam_settings")).unwrap();
        fs::write(base.join("steam_settings/steam_appid.txt"), "4115450").unwrap();
        let names = search_names("HG", &base, &base.join("HG.exe"));
        assert_eq!(game_root(&base), dir.path().join("Hidden Game"));
        assert_eq!(
            names,
            ["HG", "HG", "steam", "platform", "Hidden Game", "4115450"]
        );
        let f = folders(dir.path());
        let local = f.win_local_app_data.as_ref().unwrap();
        for name in ["TestTools.TeamFoundation", "Programs/Steam", "Hidden Game"] {
            fs::create_dir_all(local.join(name)).unwrap();
            fs::write(local.join(name).join("file.dat"), "").unwrap();
        }
        let emulator = f.win_documents.as_ref().unwrap().join("Player/4115450");
        fs::create_dir_all(&emulator).unwrap();
        fs::write(emulator.join("slot.sav"), "save").unwrap();
        let report = scan(&f, &names, None, &AtomicBool::new(false));
        let paths: Vec<_> = report.candidates.iter().map(|c| &c.path).collect();
        assert_eq!(paths.len(), 2);
        assert!(paths.contains(&&local.join("Hidden Game")));
        assert!(paths.contains(&&emulator));
    }

    #[test]
    fn searches_the_game_root_when_the_exe_is_in_a_store_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = folders(dir.path());
        let root = dir.path().join("Hidden Game");
        f.base = root.join("platform/steam");
        fs::create_dir_all(&f.base).unwrap();
        let saves = root.join("Project/Saved/SaveGames");
        fs::create_dir_all(saves.join("Steam/1")).unwrap();
        fs::write(saves.join("Steam/1/slot.sav"), "save").unwrap();
        let report = scan(&f, &[], None, &AtomicBool::new(false));
        assert_eq!(report.candidates.len(), 1);
        assert_eq!(report.candidates[0].path, saves);
    }

    #[test]
    fn launcher_names_do_not_match_folders() {
        let dir = tempfile::tempdir().unwrap();
        let f = folders(dir.path());
        let runtime = f.home.join("Runtime");
        fs::create_dir_all(&runtime).unwrap();
        fs::write(runtime.join("file.dat"), "").unwrap();
        let report = scan(&f, &["run".into()], None, &AtomicBool::new(false));
        assert!(report.candidates.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn follows_linked_locations_outside_a_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = Folders::new(Platform::Linux, dir.path().join("game"), None);
        f.home = dir.path().join("home");
        f.xdg_data = None;
        let target = dir.path().join("elsewhere");
        fs::create_dir_all(target.join("HiddenGame")).unwrap();
        fs::write(target.join("HiddenGame/save.dat"), "save").unwrap();
        let config = dir.path().join("config");
        std::os::unix::fs::symlink(&target, &config).unwrap();
        f.xdg_config = Some(config.clone());
        let report = scan(&f, &["HiddenGame".into()], None, &AtomicBool::new(false));
        assert_eq!(report.candidates.len(), 1);
        assert_eq!(report.candidates[0].path, config.join("HiddenGame"));
    }

    #[cfg(unix)]
    #[test]
    fn skips_links_into_other_folders() {
        let dir = tempfile::tempdir().unwrap();
        let f = folders(dir.path());
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("save.dat"), "save").unwrap();
        fs::create_dir_all(&f.home).unwrap();
        std::os::unix::fs::symlink(&outside, f.home.join("HiddenGame")).unwrap();
        assert!(
            scan(
                &f,
                &["HiddenGame".into()],
                Some(SystemTime::UNIX_EPOCH),
                &AtomicBool::new(false)
            )
            .candidates
            .is_empty()
        );
    }
}
