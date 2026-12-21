//! Finds local game libraries in common install locations.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::plan::path_key;

const MAX_ENTRIES: usize = 10_000;

/// Lists existing game folders under the home folder and mounted drives.
/// Searches at most 10,000 entries and follows no directory symlinks.
pub fn locations(cancel: &AtomicBool) -> Locations {
    let home = dirs::home_dir();
    let mut roots = platform_roots(home.as_deref());
    if let Some(home) = home {
        roots.push(home);
    }
    find_locations(&roots, cancel, MAX_ENTRIES)
}

/// Holds proposed scan locations and whether the search reached its entry limit.
#[derive(Default)]
pub struct Locations {
    pub folders: Vec<PathBuf>,
    pub limited: bool,
}

/// Holds found games grouped by scan location and whether the scan stopped early.
pub struct Scan {
    pub libraries: Vec<(PathBuf, Vec<crate::scan::FoundGame>)>,
    pub limited: bool,
}

/// Scans selected locations within 100,000 entries. Keeps each executable in one game.
pub fn scan(folders: &[PathBuf], cancel: &AtomicBool) -> Scan {
    let mut seen = HashSet::new();
    let mut folders: Vec<_> = folders
        .iter()
        .map(|p| dunce::canonicalize(p).unwrap_or(p.clone()))
        .filter(|p| seen.insert(path_key(p)))
        .collect();
    folders.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    let (mut games, limited) = crate::scan::scan_bounded(&folders, cancel, 100_000);
    games.sort_by_key(|g| std::cmp::Reverse(g.dir.components().count()));
    let mut libraries: Vec<_> = folders.into_iter().map(|p| (p, Vec::new())).collect();
    let mut exes = HashSet::new();
    for mut game in games {
        game.exes.retain(|p| exes.insert(path_key(p)));
        if game.exes.is_empty() {
            continue;
        }
        let dir = PathBuf::from(path_key(&game.dir));
        if let Some((_, games)) = libraries
            .iter_mut()
            .find(|(p, _)| dir.starts_with(PathBuf::from(path_key(p))))
        {
            games.push(game);
        }
    }
    Scan { libraries, limited }
}

fn find_locations(roots: &[PathBuf], cancel: &AtomicBool, limit: usize) -> Locations {
    let mut search = Search {
        result: Locations::default(),
        seen: HashSet::new(),
        remaining: limit,
        visited: HashSet::new(),
        cancel,
    };
    for root in roots {
        search.walk(root, 0);
    }
    search.result.folders.sort();
    search.result
}

struct Search<'a> {
    result: Locations,
    seen: HashSet<String>,
    remaining: usize,
    visited: HashSet<String>,
    cancel: &'a AtomicBool,
}

impl Search<'_> {
    fn walk(&mut self, dir: &Path, depth: usize) {
        if self.cancel.load(Ordering::Relaxed) || self.remaining == 0 {
            return;
        }
        if !self.visited.insert(path_key(dir)) {
            return;
        }
        if dir.file_name().is_some_and(|n| {
            ["games", "gog games", "epic games"]
                .iter()
                .any(|s| n.eq_ignore_ascii_case(s))
        }) && self.seen.insert(path_key(dir))
        {
            self.result
                .folders
                .push(dunce::canonicalize(dir).unwrap_or(dir.to_owned()));
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            if self.cancel.load(Ordering::Relaxed) {
                return;
            }
            if self.remaining == 0 {
                self.result.limited = true;
                return;
            }
            self.remaining -= 1;
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_lowercase();
            let library = matches!(name.as_str(), "games" | "gog games" | "epic games")
                || (name == "apps"
                    && dir
                        .file_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case("itch")));
            if library && self.seen.insert(path_key(&path)) {
                self.result
                    .folders
                    .push(dunce::canonicalize(&path).unwrap_or(path.clone()));
            }
            // Only descend through install containers and one level of game prefixes.
            let container = matches!(
                name.as_str(),
                "games"
                    | "program files"
                    | "program files (x86)"
                    | "itch"
                    | ".wine"
                    | "drive_c"
                    | "prefixes"
                    | "bottles"
                    | "pfx"
                    | ".local"
                    | "share"
                    | "lutris"
                    | "heroic"
                    | ".var"
                    | "app"
                    | "com.heroicgameslauncher.hgl"
                    | "com.usebottles.bottles"
                    | "data"
            );
            let prefixes = dir.file_name().is_some_and(|n| {
                ["Games", "prefixes", "bottles"]
                    .iter()
                    .any(|s| n.eq_ignore_ascii_case(s))
            });
            if depth < 9 && (container || prefixes) {
                self.walk(&path, depth + 1);
            }
        }
    }
}

#[cfg(unix)]
fn platform_roots(home: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut parents = vec![
        PathBuf::from("/mnt"),
        PathBuf::from("/media"),
        PathBuf::from("/run/media"),
    ];
    if let Some(user) = home.and_then(Path::file_name) {
        parents.push(PathBuf::from("/media").join(user));
        parents.push(PathBuf::from("/run/media").join(user));
    }
    for parent in parents {
        if let Ok(entries) = fs::read_dir(parent) {
            roots.extend(
                entries
                    .take(256)
                    .filter_map(Result::ok)
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                    .map(|e| e.path()),
            );
        }
    }
    roots
}

#[cfg(windows)]
fn platform_roots(_: Option<&Path>) -> Vec<PathBuf> {
    let drives = winsafe::GetLogicalDrives();
    (0..26)
        .filter(|bit| drives & (1 << bit) != 0)
        .map(|bit| format!("{}:\\", char::from(b'A' + bit as u8)))
        .filter(|root| {
            matches!(
                winsafe::GetDriveType(Some(root)),
                winsafe::co::DRIVE::FIXED
                    | winsafe::co::DRIVE::REMOVABLE
                    | winsafe::co::DRIVE::RAMDISK
            )
        })
        .map(PathBuf::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_libraries_and_wine_prefixes_without_searching_other_folders() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let wanted = [
            "Games",
            "Games/Heroic/Prefixes/A/drive_c/GOG Games",
            "GOG Games",
            "Program Files/Epic Games",
            "itch/apps",
            ".wine/drive_c/Games",
        ];
        for path in wanted
            .iter()
            .chain(["Documents/Work/Games", "Saved Games"].iter())
        {
            fs::create_dir_all(root.join(path)).unwrap();
        }
        let result = find_locations(
            &[root.to_owned(), root.to_owned()],
            &AtomicBool::new(false),
            1000,
        );
        assert!(!result.limited);
        assert_eq!(result.folders.len(), wanted.len());
        for path in wanted {
            assert!(
                result
                    .folders
                    .contains(&dunce::canonicalize(root.join(path)).unwrap()),
                "{path}"
            );
        }
    }

    #[test]
    fn a_drive_root_named_games_is_a_location() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("Games");
        fs::create_dir(&root).unwrap();
        let result = find_locations(std::slice::from_ref(&root), &AtomicBool::new(false), 100);
        assert_eq!(result.folders, [dunce::canonicalize(root).unwrap()]);
    }

    #[test]
    fn overlapping_libraries_keep_each_executable_once() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("GOG Games/Example")).unwrap();
        fs::write(root.join("GOG Games/Example/game.exe"), []).unwrap();
        let report = scan(
            &[root.to_owned(), root.join("GOG Games"), root.to_owned()],
            &AtomicBool::new(false),
        );
        assert!(!report.limited);
        let games: Vec<_> = report
            .libraries
            .iter()
            .flat_map(|(_, games)| games)
            .collect();
        assert_eq!(games.len(), 1);
        assert_eq!(
            games[0].dir,
            dunce::canonicalize(root.join("GOG Games/Example")).unwrap()
        );
        assert_eq!(games[0].exes.len(), 1);
    }

    #[test]
    fn search_stops_at_limit_or_cancellation() {
        let temp = tempfile::tempdir().unwrap();
        for name in ["Games", "GOG Games", "itch"] {
            fs::create_dir(temp.path().join(name)).unwrap();
        }
        let roots = [temp.path().to_owned()];
        let result = find_locations(&roots, &AtomicBool::new(false), 1);
        assert!(result.limited);
        assert!(result.folders.len() <= 1);
        assert!(
            find_locations(&roots, &AtomicBool::new(true), 100)
                .folders
                .is_empty()
        );
    }

    #[cfg(unix)]
    #[test]
    fn skips_directory_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("Games")).unwrap();
        std::os::unix::fs::symlink(temp.path(), temp.path().join("Games/loop")).unwrap();
        let result = find_locations(&[temp.path().to_owned()], &AtomicBool::new(false), 100);
        assert_eq!(result.folders.len(), 1);
        assert!(!result.limited);
    }
}
