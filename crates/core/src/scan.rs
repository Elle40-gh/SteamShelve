//! Finds games and their executables in folders the user chose.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::names;
use crate::plan::normalize_name;

/// Folder levels searched inside a game folder; files directly in it are level 1.
const MAX_DEPTH: usize = 4;

/// Folders never searched, compared lowercase.
const SKIPPED_DIRS: &[&str] = &[
    "_commonredist",
    "commonredist",
    "_redist",
    "redist",
    "redistributables",
    "__installer",
    "installer",
    "directx",
    "dotnet",
    "vcredist",
    "easyanticheat",
    "battleye",
    "thirdparty",
    "prerequisites",
    "jre",
    "jdk",
    "monobleedingedge",
];

/// Substrings of lowercase file stems that mark helper executables.
const HELPER_MARKERS: &[&str] = &[
    "unins",
    "setup",
    "redist",
    "crash",
    "dxweb",
    "dotnetfx",
    "easyanticheat",
    "notification_helper",
    "epicwebhelper",
    "quicksfv",
    "prereq",
    "beservice",
    "cefprocess",
    "qtwebengine",
    "oalinst",
    "physx",
];

/// A game folder and the executables found in it, best match first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundGame {
    /// The display name: the game folder's name, readable per [`names::display_name`].
    pub name: String,
    pub dir: PathBuf,
    /// Empty when no executable was found.
    pub exes: Vec<PathBuf>,
}

/// Scans `folders` and returns the games found, in folder order and by name within a
/// folder. A folder that directly contains executables is one game; otherwise each
/// subfolder is one game. A folder with a `steamapps` subfolder is a Steam library root
/// and is scanned at `steamapps/common`.
/// Unreadable folders are skipped.
pub fn scan_folders(folders: &[PathBuf]) -> Vec<FoundGame> {
    scan_with_budget(folders, &mut Budget::unlimited())
}

/// Scans folders with an entry limit and cancellation. Returns whether the scan stopped early.
pub fn scan_bounded(
    folders: &[PathBuf],
    cancel: &AtomicBool,
    entries: usize,
) -> (Vec<FoundGame>, bool) {
    let mut budget = Budget {
        remaining: entries,
        cancel: Some(cancel),
        stopped: false,
    };
    let games = scan_with_budget(folders, &mut budget);
    (games, budget.stopped)
}

struct Budget<'a> {
    remaining: usize,
    cancel: Option<&'a AtomicBool>,
    stopped: bool,
}

impl Budget<'_> {
    fn unlimited() -> Self {
        Self {
            remaining: usize::MAX,
            cancel: None,
            stopped: false,
        }
    }

    fn take(&mut self) -> bool {
        if self.remaining == 0 || self.cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            self.stopped = true;
            return false;
        }
        self.remaining -= 1;
        true
    }
}

fn scan_with_budget(folders: &[PathBuf], budget: &mut Budget<'_>) -> Vec<FoundGame> {
    let mut games = Vec::new();
    for folder in folders {
        if !budget.take() {
            break;
        }
        let folder = dunce::canonicalize(folder).unwrap_or_else(|_| folder.clone());
        let steamapps = folder.join("steamapps");
        let folder = if steamapps.is_dir() {
            steamapps.join("common")
        } else {
            folder
        };

        if !direct_executables(&folder, budget).is_empty() {
            games.push(scan_game_with_budget(&folder, budget));
            continue;
        }
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .take_while(|_| budget.take())
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .filter(|p| !is_skipped_dir(p))
            .collect();
        dirs.sort_by_key(|p| file_name(p).to_lowercase());
        for dir in dirs {
            if !budget.take() {
                break;
            }
            games.push(scan_game_with_budget(&dir, budget));
        }
    }
    games
}

/// Returns the game in `dir` with its executables ranked.
pub fn scan_game(dir: &Path) -> FoundGame {
    scan_game_with_budget(dir, &mut Budget::unlimited())
}

fn scan_game_with_budget(dir: &Path, budget: &mut Budget<'_>) -> FoundGame {
    let name = file_name(dir).to_owned();
    let mut found = Vec::new();
    walk(dir, 1, &mut found, budget);
    let game_key = normalize_name(&name);
    let mut ranked: Vec<(i64, PathBuf)> = found
        .into_iter()
        .map(|f| (score(&game_key, &f), f.path))
        .collect();
    ranked.sort_by(|(sa, pa), (sb, pb)| {
        sb.cmp(sa)
            .then(pa.as_os_str().len().cmp(&pb.as_os_str().len()))
            .then(pa.cmp(pb))
    });
    let exes: Vec<PathBuf> = ranked.into_iter().map(|(_, p)| p).collect();
    FoundGame {
        name: names::display_name(&name, exes.first().map(PathBuf::as_path)),
        dir: dir.to_path_buf(),
        exes,
    }
}

struct Found {
    path: PathBuf,
    depth: usize,
    size: u64,
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<Found>, budget: &mut Budget<'_>) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        if !budget.take() {
            break;
        }
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if !is_skipped_dir(&path) {
                walk(&path, depth + 1, out, budget);
            }
            continue;
        }
        // Follows file symlinks; directory symlinks are not walked.
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_file() && is_game_executable(&path) {
            out.push(Found {
                path,
                depth,
                size: meta.len(),
            });
        }
    }
}

fn direct_executables(dir: &Path, budget: &mut Budget<'_>) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .take_while(|_| budget.take())
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file() && is_game_executable(p))
        .collect()
}

fn file_name(path: &Path) -> &str {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
}

fn is_skipped_dir(path: &Path) -> bool {
    let name = file_name(path).to_lowercase();
    name.starts_with('.') || name.ends_with("_data") || SKIPPED_DIRS.contains(&name.as_str())
}

/// Returns true for a launchable file that is not a helper. Linux binaries without an
/// extension are recognised by their ELF header; the executable bit is not used because
/// NTFS and exFAT mounts set it on every file.
fn is_game_executable(path: &Path) -> bool {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_lowercase();
    if stem.ends_with("_eac") || HELPER_MARKERS.iter().any(|m| stem.contains(m)) {
        return false;
    }
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => matches!(
            ext.to_lowercase().as_str(),
            "exe" | "x86_64" | "x86" | "sh" | "appimage"
        ),
        None => is_elf(path),
    }
}

fn is_elf(path: &Path) -> bool {
    let mut magic = [0u8; 4];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok_and(|()| magic == *b"\x7fELF")
}

fn score(game_key: &str, found: &Found) -> i64 {
    let stem = found
        .path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let key = normalize_name(stem);
    let lower = stem.to_lowercase();
    let mut score = 0;
    if !key.is_empty() && !game_key.is_empty() {
        if key == game_key {
            score += 100;
        } else if key.contains(game_key) || game_key.contains(&key) {
            score += 60;
        }
    }
    score -= 15 * (found.depth as i64 - 1);
    for (marker, penalty) in [("launcher", 20), ("server", 30), ("editor", 20)] {
        if lower.contains(marker) {
            score -= penalty;
        }
    }
    if found
        .path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("sh"))
    {
        score -= 5;
    }
    score + (found.size / (1024 * 1024)).min(100) as i64 / 10
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tree(tempfile::TempDir);

    impl Tree {
        fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }

        fn file(&self, rel: &str, size: usize) -> &Self {
            let path = self.0.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, vec![0u8; size]).unwrap();
            self
        }

        fn elf(&self, rel: &str) -> &Self {
            let path = self.0.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"\x7fELF\x02\x01\x01").unwrap();
            self
        }

        fn root(&self) -> PathBuf {
            dunce::canonicalize(self.0.path()).unwrap()
        }

        fn scan(&self) -> Vec<FoundGame> {
            scan_folders(&[self.root()])
        }

        /// Returns each game's name and its executables relative to the game folder.
        fn summary(&self) -> Vec<(String, Vec<String>)> {
            self.scan()
                .into_iter()
                .map(|g| {
                    let exes = g
                        .exes
                        .iter()
                        .map(|e| {
                            e.strip_prefix(&g.dir)
                                .unwrap()
                                .to_string_lossy()
                                .replace('\\', "/")
                        })
                        .collect();
                    (g.name, exes)
                })
                .collect()
        }
    }

    #[test]
    fn bounded_scan_stops_on_cancellation_and_entry_limit() {
        let t = Tree::new();
        t.file("Example/game.exe", 1);
        let folders = [t.root()];
        let (games, stopped) = scan_bounded(&folders, &AtomicBool::new(true), 100);
        assert!(stopped);
        assert!(games.is_empty());
        let (games, stopped) = scan_bounded(&folders, &AtomicBool::new(false), 1);
        assert!(stopped);
        assert!(games.is_empty());
        let (games, stopped) = scan_bounded(&folders, &AtomicBool::new(false), 100);
        assert!(!stopped);
        assert_eq!(games, t.scan());
    }

    const MB: usize = 1024 * 1024;

    #[test]
    fn unity_game_skips_crash_handler_and_data_folder() {
        let t = Tree::new();
        t.file("Sephiria/Sephiria.exe", MB)
            .file("Sephiria/UnityCrashHandler64.exe", 2 * MB)
            .file("Sephiria/Sephiria_Data/Plugins/helper.exe", MB)
            .file("Sephiria/MonoBleedingEdge/x86_64/mono.exe", MB);
        assert_eq!(
            t.summary(),
            [("Sephiria".into(), vec!["Sephiria.exe".into()])]
        );
    }

    #[test]
    fn unreal_game_prefers_top_level_bootstrap_over_shipping() {
        let t = Tree::new();
        t.file("Dinoblade Demo/DinoBlade.exe", MB / 4)
            .file(
                "Dinoblade Demo/DinoBlade/Binaries/Win64/DinoBlade-Win64-Shipping.exe",
                3 * MB,
            )
            .file(
                "Dinoblade Demo/Engine/Binaries/Win64/CrashReportClient.exe",
                MB,
            )
            .file("Dinoblade Demo/Engine/Binaries/Win64/EpicWebHelper.exe", MB)
            .file("Dinoblade Demo/Engine/Binaries/ThirdParty/x/tool.exe", MB);
        let games = t.summary();
        assert_eq!(games[0].1[0], "DinoBlade.exe");
        assert_eq!(games[0].1.len(), 2);
    }

    #[test]
    fn exact_name_beats_partial_and_server() {
        let t = Tree::new();
        t.file("Terraria/Terraria.exe", 25 * MB)
            .file("Terraria/TerrariaServer.exe", 25 * MB)
            .file("Terraria/dotNetFx40_Full_setup.exe", MB)
            .file("Noita/noita_dev.exe", 16 * MB)
            .file("Noita/noita.exe", 14 * MB)
            .file("Noita/unins000.exe", MB);
        assert_eq!(
            t.summary(),
            [
                (
                    "Noita".into(),
                    vec!["noita.exe".into(), "noita_dev.exe".into()]
                ),
                (
                    "Terraria".into(),
                    vec!["Terraria.exe".into(), "TerrariaServer.exe".into()]
                ),
            ]
        );
    }

    #[test]
    fn subfolder_with_game_named_exe_wins() {
        let t = Tree::new();
        t.file("Bloodborne/bbport-windows/Bloodborne.exe", MB)
            .file("Bloodborne/bbport-windows/updater.exe", 2 * MB);
        assert_eq!(t.summary()[0].1[0], "bbport-windows/Bloodborne.exe");
    }

    #[test]
    fn linux_native_games_are_found_by_extension_and_elf_header() {
        let t = Tree::new();
        t.file("N++/N++.bin.x86_64", MB)
            .file("N++/NPP/Shaders/glslvk/buildSPIRV.sh", 10)
            .file("RimWorld/start_RimWorld.sh", 10)
            .elf("Celeste/Celeste")
            .file("Celeste/Celeste.dll", MB)
            .file("Celeste/readme", 10);
        assert_eq!(
            t.summary(),
            [
                ("Celeste".into(), vec!["Celeste".into()]),
                (
                    "N++".into(),
                    vec![
                        "N++.bin.x86_64".into(),
                        "NPP/Shaders/glslvk/buildSPIRV.sh".into()
                    ]
                ),
                ("RimWorld".into(), vec!["start_RimWorld.sh".into()]),
            ]
        );
    }

    #[test]
    fn folder_with_only_redistributables_has_no_executables() {
        let t = Tree::new();
        t.file("Redist Only/_CommonRedist/vcredist/vc_redist.x64.exe", MB)
            .file("Redist Only/unins000.exe", MB);
        assert_eq!(t.summary(), [("Redist Only".into(), vec![])]);
    }

    #[test]
    fn folder_with_direct_executables_is_one_game() {
        let t = Tree::new();
        t.file("CrossCode.exe", 2 * MB)
            .file("notification_helper.exe", MB)
            .file("assets/x.png", 10);
        let games = t.scan();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].dir, t.root());
        assert_eq!(games[0].exes, [t.root().join("CrossCode.exe")]);
    }

    #[test]
    fn steam_library_root_is_scanned_at_steamapps_common() {
        let t = Tree::new();
        t.file("steamapps/common/Game A/a.exe", MB)
            .file("steamapps/appmanifest_1.acf", 10);
        let games = t.summary();
        assert_eq!(games, [("Game A".into(), vec!["a.exe".into()])]);
    }

    #[test]
    fn steam_library_root_without_common_has_no_games() {
        let t = Tree::new();
        t.file("steamapps/appmanifest_1.acf", 10);
        assert!(t.scan().is_empty());
    }

    #[test]
    fn files_deeper_than_the_limit_are_ignored() {
        let t = Tree::new();
        t.file("Deep/a/b/c/d/game.exe", MB);
        assert_eq!(t.summary(), [("Deep".into(), vec![])]);
    }
}
