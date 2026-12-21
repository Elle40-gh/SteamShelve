//! Decides, for each picked executable, whether it can be imported. Builds an
//! [`ImportPlan`] and changes nothing on disk.

use std::path::{Component, Path, PathBuf};

use crate::art::ArtChoice;
use crate::launch;
use crate::names;
use crate::scan::FoundGame;
use crate::shortcuts::{Shortcut, unquote};
use crate::steam::InstalledGame;

/// Ancestor folders checked for a name matching the executable.
const NAME_MATCH_DEPTH: usize = 4;

/// Folder names skipped when choosing a default display name.
const GENERIC_FOLDERS: &[&str] = &[
    "bin", "bin32", "bin64", "x64", "x86", "x86_64", "win64", "win32", "binaries", "game",
];

/// An executable the user picked, with optional per-item settings.
#[derive(Debug, Clone, Default)]
pub struct Candidate {
    pub exe: PathBuf,
    /// Display name; derived from the folders when `None`.
    pub name: Option<String>,
    /// SteamGridDB search term; the display name when `None`.
    pub search: Option<String>,
    /// Import even if the executable is inside a game Steam installed.
    pub allow_steam_game: bool,
    /// Art to download; the top SteamGridDB match for `search` when `None`.
    pub art: Option<ArtChoice>,
}

/// What the importer knows about the target Steam install.
#[derive(Debug, Clone, Default)]
pub struct PlanContext<'a> {
    pub existing: Vec<Shortcut<'a>>,
    /// Games Steam installed, as returned by `steam::installed_games`.
    pub steam_games: Vec<InstalledGame>,
    pub flatpak: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    New,
    /// An existing shortcut points at the same executable.
    AlreadyImported {
        name: String,
    },
    /// An earlier candidate in the same plan is the same executable.
    DuplicateInBatch,
    /// Inside the folder of a game Steam installed.
    SteamGame {
        name: String,
    },
    NotAFile,
    /// A scanned game folder with no executable found.
    NoExecutable,
}

impl Status {
    pub fn is_new(&self) -> bool {
        matches!(self, Status::New)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    /// An existing shortcut has the same name and a different executable.
    NameInUse { exe: String },
    /// Imported from inside a Steam game's folder because the candidate allowed it.
    SteamGame { name: String },
    /// Flatpak Steam needs filesystem permission for this folder to launch the game.
    FlatpakAccess { dir: PathBuf },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanItem {
    /// Canonical path when it exists, else the path as given.
    pub exe: PathBuf,
    pub start_dir: PathBuf,
    pub name: String,
    pub search: String,
    pub art: Option<ArtChoice>,
    pub status: Status,
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportPlan {
    pub items: Vec<PlanItem>,
}

impl ImportPlan {
    /// Returns the items that will be imported.
    pub fn new_items(&self) -> impl Iterator<Item = &PlanItem> {
        self.items.iter().filter(|i| i.status.is_new())
    }
}

/// Builds the plan for `candidates`, in order. Reads file metadata only.
pub fn build_plan(candidates: &[Candidate], context: &PlanContext<'_>) -> ImportPlan {
    let existing: Vec<(String, &Shortcut<'_>)> = context
        .existing
        .iter()
        .map(|s| (path_key(Path::new(unquote(launch::game_exe(s)))), s))
        .collect();
    let game_dirs: Vec<(String, &InstalledGame)> = context
        .steam_games
        .iter()
        .map(|game| (path_key(&game.dir), game))
        .collect();
    let mut seen: Vec<String> = Vec::new();

    let items = candidates
        .iter()
        .map(|candidate| {
            let exe = dunce::canonicalize(&candidate.exe).unwrap_or_else(|_| candidate.exe.clone());
            let start_dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
            let name = candidate.name.clone().unwrap_or_else(|| default_name(&exe));
            let search = candidate.search.clone().unwrap_or_else(|| name.clone());
            let key = path_key(&exe);
            let steam_game = game_dirs
                .iter()
                .find(|(dir, _)| is_under(&key, dir))
                .map(|(_, game)| game.name.clone());

            let mut warnings = Vec::new();
            let status = if !exe.is_file() {
                Status::NotAFile
            } else if let Some((_, shortcut)) = existing.iter().find(|(k, _)| *k == key) {
                Status::AlreadyImported {
                    name: shortcut.name.to_owned(),
                }
            } else if seen.contains(&key) {
                Status::DuplicateInBatch
            } else {
                match steam_game {
                    Some(name) if !candidate.allow_steam_game => Status::SteamGame { name },
                    Some(name) => {
                        warnings.push(Warning::SteamGame { name });
                        Status::New
                    }
                    None => Status::New,
                }
            };

            if status.is_new() {
                seen.push(key);
                if let Some((_, shortcut)) = existing
                    .iter()
                    .find(|(_, s)| s.name.eq_ignore_ascii_case(&name))
                {
                    warnings.push(Warning::NameInUse {
                        exe: unquote(launch::game_exe(shortcut)).to_owned(),
                    });
                }
                if context.flatpak {
                    warnings.push(Warning::FlatpakAccess {
                        dir: start_dir.clone(),
                    });
                }
            }

            PlanItem {
                exe,
                start_dir,
                name,
                search,
                art: candidate.art.clone(),
                status,
                warnings,
            }
        })
        .collect();
    ImportPlan { items }
}

/// Builds the plan for scanned games, one item per game, named after its folder. Picks
/// the game's first executable that is already imported, else its best match.
pub fn build_scan_plan(
    games: &[FoundGame],
    allow_steam_game: bool,
    context: &PlanContext<'_>,
) -> ImportPlan {
    let existing: Vec<String> = context
        .existing
        .iter()
        .map(|s| path_key(Path::new(unquote(launch::game_exe(s)))))
        .collect();
    let candidates: Vec<Candidate> = games
        .iter()
        .map(|game| {
            let exe = game
                .exes
                .iter()
                .find(|exe| existing.contains(&path_key(exe)))
                .or(game.exes.first())
                .unwrap_or(&game.dir);
            Candidate {
                exe: exe.clone(),
                name: Some(game.name.clone()),
                search: None,
                allow_steam_game,
                art: None,
            }
        })
        .collect();
    let mut plan = build_plan(&candidates, context);
    for (item, game) in plan.items.iter_mut().zip(games) {
        if game.exes.is_empty() {
            item.status = Status::NoExecutable;
            item.warnings.clear();
        }
    }
    plan
}

/// Returns the default display name of a picked executable: the nearest ancestor folder
/// (up to [`NAME_MATCH_DEPTH`] levels) whose [`normalize_name`] equals the file stem's;
/// else the nearest ancestor that is not generic (`bin`, `x64`, ...); else the file stem.
/// The result goes through [`names::display_name`].
pub fn default_name(exe: &Path) -> String {
    names::display_name(&folder_name(exe), Some(exe))
}

fn folder_name(exe: &Path) -> String {
    let stem = exe
        .file_stem()
        .and_then(|s| s.to_str())
        .map(normalize_name)
        .unwrap_or_default();
    if !stem.is_empty()
        && let Some(name) = exe
            .ancestors()
            .skip(1)
            .take(NAME_MATCH_DEPTH)
            .filter_map(|dir| dir.file_name()?.to_str())
            .find(|name| normalize_name(name) == stem)
    {
        return name.to_owned();
    }
    exe.ancestors()
        .skip(1)
        .filter_map(|dir| dir.file_name()?.to_str())
        .find(|name| {
            !GENERIC_FOLDERS
                .iter()
                .any(|generic| name.eq_ignore_ascii_case(generic))
        })
        .or_else(|| exe.file_stem()?.to_str())
        .unwrap_or_default()
        .to_owned()
}

/// Returns `name` lowercased with everything but ASCII letters and digits removed.
pub fn normalize_name(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Returns a comparison key for a path: canonical when the path exists, else lexically
/// normalized; lowercase with `\` separators on Windows.
pub fn path_key(path: &Path) -> String {
    let path = dunce::canonicalize(path).unwrap_or_else(|_| lexical_normalize(path));
    let key = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        key.replace('/', "\\").to_lowercase()
    } else {
        key
    }
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Returns true if `key` is `dir` or inside it. Both are [`path_key`] values.
fn is_under(key: &str, dir: &str) -> bool {
    let sep = std::path::MAIN_SEPARATOR;
    key == dir
        || key
            .strip_prefix(dir)
            .is_some_and(|rest| rest.starts_with(sep) || dir.ends_with(sep))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_keys_follow_platform_case_rules() {
        let dir = tempfile::tempdir().unwrap();
        let upper = dir.path().join("Games");
        let lower = dir.path().join("games");
        assert_eq!(path_key(&upper) == path_key(&lower), cfg!(windows));
        assert_eq!(
            path_key(&upper),
            path_key(&dir.path().join("other/../Games"))
        );
    }

    use std::fs;
    use tempfile::TempDir;

    struct Setup {
        dir: TempDir,
    }

    impl Setup {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
            }
        }

        fn file(&self, rel: &str) -> PathBuf {
            let path = self.dir.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"").unwrap();
            dunce::canonicalize(path).unwrap()
        }

        fn path(&self, rel: &str) -> PathBuf {
            self.dir.path().join(rel)
        }
    }

    fn candidate(exe: &Path) -> Candidate {
        Candidate {
            exe: exe.to_path_buf(),
            ..Default::default()
        }
    }

    fn shortcut<'a>(name: &'a str, exe: &'a str) -> Shortcut<'a> {
        Shortcut {
            key: "0",
            launch_options: "",
            last_played: 0,
            app_id: 1,
            name,
            exe,
            start_dir: "",
            icon: "",
        }
    }

    fn statuses(plan: &ImportPlan) -> Vec<&Status> {
        plan.items.iter().map(|i| &i.status).collect()
    }

    #[test]
    fn new_executable_gets_folder_name_and_start_dir() {
        let s = Setup::new();
        let exe = s.file("Hollow Knight/hollow_knight.x86_64");
        let plan = build_plan(&[candidate(&exe)], &PlanContext::default());
        let item = &plan.items[0];
        assert_eq!(item.status, Status::New);
        assert_eq!(item.name, "Hollow Knight");
        assert_eq!(item.search, "Hollow Knight");
        assert_eq!(item.start_dir, exe.parent().unwrap());
        assert!(item.warnings.is_empty());
    }

    #[test]
    fn folders_and_missing_files_are_not_files() {
        let s = Setup::new();
        fs::create_dir_all(s.path("Folder")).unwrap();
        let plan = build_plan(
            &[
                candidate(&s.path("Folder")),
                candidate(&s.path("missing.exe")),
            ],
            &PlanContext::default(),
        );
        assert_eq!(statuses(&plan), [&Status::NotAFile, &Status::NotAFile]);
    }

    #[test]
    fn existing_shortcut_matches_quoted_and_unnormalized_paths() {
        let s = Setup::new();
        let exe = s.file("Game A/game.exe");
        let quoted = format!("\"{}\"", exe.display());
        let dotted = format!("{}/./x/../game.exe", exe.parent().unwrap().display());
        for stored in [quoted.as_str(), exe.to_str().unwrap(), dotted.as_str()] {
            let context = PlanContext {
                existing: vec![shortcut("Old Name", stored)],
                ..Default::default()
            };
            let plan = build_plan(&[candidate(&exe)], &context);
            assert_eq!(
                plan.items[0].status,
                Status::AlreadyImported {
                    name: "Old Name".into()
                },
                "stored as {stored}"
            );
        }
    }

    #[test]
    fn existing_shortcut_to_a_deleted_file_does_not_match_others() {
        let s = Setup::new();
        let exe = s.file("Game/game.exe");
        let gone = s.path("Gone/game.exe");
        let context = PlanContext {
            existing: vec![shortcut("Gone", gone.to_str().unwrap())],
            ..Default::default()
        };
        let plan = build_plan(&[candidate(&exe)], &context);
        assert_eq!(plan.items[0].status, Status::New);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_path_matches_existing_shortcut_to_target() {
        let s = Setup::new();
        let exe = s.file("Real/game.exe");
        std::os::unix::fs::symlink(exe.parent().unwrap(), s.path("Link")).unwrap();
        let context = PlanContext {
            existing: vec![shortcut("Game", exe.to_str().unwrap())],
            ..Default::default()
        };
        let plan = build_plan(&[candidate(&s.path("Link/game.exe"))], &context);
        assert!(matches!(
            plan.items[0].status,
            Status::AlreadyImported { .. }
        ));
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_match_case_insensitively() {
        let s = Setup::new();
        let exe = s.file("Game/Game.exe");
        let upper = exe.to_str().unwrap().to_uppercase();
        let context = PlanContext {
            existing: vec![shortcut("Game", &upper)],
            ..Default::default()
        };
        let plan = build_plan(&[candidate(&exe)], &context);
        assert!(matches!(
            plan.items[0].status,
            Status::AlreadyImported { .. }
        ));
    }

    #[test]
    fn same_executable_twice_in_one_batch_is_skipped_the_second_time() {
        let s = Setup::new();
        let exe = s.file("Game/game.exe");
        let plan = build_plan(&[candidate(&exe), candidate(&exe)], &PlanContext::default());
        assert_eq!(statuses(&plan), [&Status::New, &Status::DuplicateInBatch]);
    }

    #[test]
    fn steam_game_files_are_refused_unless_allowed() {
        let s = Setup::new();
        let common = dunce::canonicalize(s.dir.path())
            .unwrap()
            .join("Lib/steamapps/common");
        let skse = s.file("Lib/steamapps/common/Skyrim/skse64_loader.exe");
        let own = s.file("Lib/steamapps/common/Bloodborne/Bloodborne.exe");
        let prefix = s.file("Lib/steamapps/common/SkyrimX/game.exe");
        let context = PlanContext {
            steam_games: vec![InstalledGame {
                app_id: 489_830,
                name: "Skyrim Special Edition".into(),
                dir: common.join("Skyrim"),
            }],
            ..Default::default()
        };

        let plan = build_plan(
            &[candidate(&skse), candidate(&own), candidate(&prefix)],
            &context,
        );
        assert_eq!(
            statuses(&plan),
            [
                &Status::SteamGame {
                    name: "Skyrim Special Edition".into()
                },
                &Status::New,
                &Status::New,
            ]
        );

        let allowed = Candidate {
            allow_steam_game: true,
            ..candidate(&skse)
        };
        let plan = build_plan(&[allowed], &context);
        assert_eq!(plan.items[0].status, Status::New);
        assert_eq!(
            plan.items[0].warnings,
            [Warning::SteamGame {
                name: "Skyrim Special Edition".into()
            }]
        );
    }

    #[test]
    fn same_name_with_different_exe_warns() {
        let s = Setup::new();
        let exe = s.file("Celeste/game.exe");
        let context = PlanContext {
            existing: vec![shortcut("celeste", "\"/elsewhere/game.exe\"")],
            ..Default::default()
        };
        let plan = build_plan(&[candidate(&exe)], &context);
        assert_eq!(plan.items[0].status, Status::New);
        assert_eq!(
            plan.items[0].warnings,
            [Warning::NameInUse {
                exe: "/elsewhere/game.exe".into()
            }]
        );
    }

    #[test]
    fn flatpak_steam_warns_about_folder_access() {
        let s = Setup::new();
        let exe = s.file("Game/game.exe");
        let context = PlanContext {
            flatpak: true,
            ..Default::default()
        };
        let plan = build_plan(&[candidate(&exe)], &context);
        assert_eq!(
            plan.items[0].warnings,
            [Warning::FlatpakAccess {
                dir: exe.parent().unwrap().to_path_buf()
            }]
        );
    }

    #[test]
    fn given_name_and_search_override_defaults() {
        let s = Setup::new();
        let exe = s.file("Game/game.exe");
        let c = Candidate {
            name: Some("My Game".into()),
            search: Some("Game GOTY".into()),
            ..candidate(&exe)
        };
        let plan = build_plan(&[c], &PlanContext::default());
        assert_eq!(plan.items[0].name, "My Game");
        assert_eq!(plan.items[0].search, "Game GOTY");
    }

    #[test]
    fn default_name_skips_generic_folders() {
        assert_eq!(
            default_name(Path::new(
                "/g/Stray/Hk_project/Binaries/Win64/Hk-Shipping.exe"
            )),
            "Hk project"
        );
        assert_eq!(
            default_name(Path::new("/g/Celeste/bin/x64/Celeste")),
            "Celeste"
        );
        assert_eq!(default_name(Path::new("/bin/x64/tool.exe")), "tool");
    }

    #[test]
    fn scan_plan_selects_an_already_imported_executable() {
        let s = Setup::new();
        let bootstrap = s.file("Dino/Dino.exe");
        let shipping = s.file("Dino/Bin/Dino-Shipping.exe");
        let game = FoundGame {
            name: "Dino".into(),
            dir: bootstrap.parent().unwrap().to_path_buf(),
            exes: vec![bootstrap.clone(), shipping.clone()],
        };
        let stored = format!("\"{}\"", shipping.display());
        let context = PlanContext {
            existing: vec![shortcut("Dino", &stored)],
            ..Default::default()
        };
        let plan = build_scan_plan(&[game], false, &context);
        assert_eq!(plan.items[0].exe, shipping);
        assert!(matches!(
            plan.items[0].status,
            Status::AlreadyImported { .. }
        ));
    }

    #[test]
    fn scan_plan_marks_games_without_executables() {
        let s = Setup::new();
        fs::create_dir_all(s.path("Empty")).unwrap();
        let game = FoundGame {
            name: "Empty".into(),
            dir: s.path("Empty"),
            exes: vec![],
        };
        let plan = build_scan_plan(&[game], false, &PlanContext::default());
        assert_eq!(plan.items[0].status, Status::NoExecutable);
        assert_eq!(plan.items[0].name, "Empty");
    }

    #[test]
    fn default_name_prefers_an_ancestor_named_like_the_exe() {
        assert_eq!(
            default_name(Path::new("/g/Bloodborne/bbport-windows/Bloodborne.exe")),
            "Bloodborne"
        );
        assert_eq!(
            default_name(Path::new("/g/Stray/Hk_project/Binaries/Win64/Stray.exe")),
            "Stray"
        );
        assert_eq!(
            default_name(Path::new("/g/Hollow Knight/hollow_knight.x86_64")),
            "Hollow Knight"
        );
    }

    #[test]
    fn is_under_requires_a_separator_boundary() {
        let sep = std::path::MAIN_SEPARATOR;
        let dir = format!("{sep}lib{sep}steamapps");
        assert!(is_under(&format!("{dir}{sep}common{sep}g.exe"), &dir));
        assert!(!is_under(&format!("{dir}X{sep}g.exe"), &dir));
    }
}
