//! Inspects and edits existing shortcuts: broken and duplicate detection, relink
//! matches, saving staged edits, and shortcuts.vdf backups.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::art;
use crate::launch;
use crate::plan::{normalize_name, path_key};
use crate::scan::FoundGame;
use crate::shortcuts::{self, ShortcutsError, ShortcutsFile, quote, unquote};
use crate::steam;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    /// The executable path does not exist.
    Broken,
    /// Another shortcut points at the same executable and was played more recently.
    Duplicate,
    Ok,
}

/// One existing shortcut with its state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The entry key in the loaded file.
    pub key: String,
    pub app_id: u32,
    pub name: String,
    /// The executable without quotes.
    pub exe: String,
    /// The start folder without quotes.
    pub start_dir: String,
    /// The launch options with the save sync wrapper and `%command%` at the start, also
    /// when the file stores the wrapper as `exe` (see [`launch::stored_command`]).
    pub launch_options: String,
    /// The `icon` field; empty for Steam's default icon.
    pub icon: String,
    /// Unix time of the last launch; 0 when never played.
    pub last_played: u32,
    pub state: State,
    /// The file stores `exe` and `LaunchOptions` in another form than
    /// [`launch::stored_command`] writes on this system; saving the entry rewrites them.
    pub restore_command: bool,
}

/// Returns the game exe (quoted as stored) and the launch options of `s`, with the save
/// sync wrapper in the launch options.
fn command_of(s: &shortcuts::Shortcut<'_>) -> (String, String) {
    match launch::game_command(s.exe, s.launch_options, s.start_dir) {
        Some((exe, options)) => (exe.to_owned(), options),
        None => (s.exe.to_owned(), s.launch_options.to_owned()),
    }
}

/// Returns every shortcut of `file` with its state. A shortcut is broken when its
/// executable is a path that does not exist; a bare command (`flatpak`) is not checked.
/// Among shortcuts with the same executable and game arguments (`launch::game_args`), the
/// most recently played is OK and the others are duplicates. Launcher shortcuts share an
/// executable and differ by arguments.
pub fn inspect(file: &ShortcutsFile) -> Vec<Entry> {
    let mut entries: Vec<Entry> = file
        .shortcuts()
        .into_iter()
        .map(|s| {
            let (quoted_exe, launch_options) = command_of(&s);
            let stored = launch::stored_command(&quoted_exe, &launch_options);
            let restore_command = stored != (s.exe.to_owned(), s.launch_options.to_owned());
            let exe = unquote(&quoted_exe).to_owned();
            let state = if is_path(&exe) && !Path::new(&exe).is_file() {
                State::Broken
            } else {
                State::Ok
            };
            Entry {
                key: s.key.to_owned(),
                app_id: s.app_id,
                name: s.name.to_owned(),
                exe,
                start_dir: unquote(s.start_dir).to_owned(),
                launch_options,
                icon: s.icon.to_owned(),
                last_played: s.last_played,
                state,
                restore_command,
            }
        })
        .collect();

    let keys: Vec<Option<(String, String)>> = entries
        .iter()
        .map(|e| {
            is_path(&e.exe).then(|| {
                (
                    path_key(Path::new(&e.exe)),
                    launch::game_args(&e.launch_options),
                )
            })
        })
        .collect();
    for i in 0..entries.len() {
        let Some(key) = &keys[i] else { continue };
        // The kept copy is the most recently played; ties keep the first in the file.
        let kept = (0..entries.len())
            .filter(|&j| keys[j].as_ref() == Some(key))
            .max_by_key(|&j| (entries[j].last_played, std::cmp::Reverse(j)))
            .expect("i matches itself");
        if kept != i && entries[i].state == State::Ok {
            entries[i].state = State::Duplicate;
        }
    }
    entries
}

fn is_path(exe: &str) -> bool {
    exe.contains('/') || exe.contains('\\')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchReason {
    /// A found executable has the same file name.
    SameFileName,
    /// A found game folder has the same or a similar name as the shortcut.
    SimilarName,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelinkCandidate {
    pub exe: PathBuf,
    pub reason: MatchReason,
}

/// Returns executables from `games` that may be the moved executable of a shortcut
/// named `name`: same file name first, then the best executable of games whose
/// normalized name equals or contains the shortcut's.
pub fn relink_candidates(name: &str, exe: &str, games: &[FoundGame]) -> Vec<RelinkCandidate> {
    let file_name = Path::new(exe)
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase());
    let mut found: Vec<RelinkCandidate> = Vec::new();
    let mut push = |exe: &Path, reason| {
        if !found.iter().any(|c| c.exe == exe) {
            found.push(RelinkCandidate {
                exe: exe.to_path_buf(),
                reason,
            });
        }
    };
    if let Some(file_name) = &file_name {
        for candidate in games.iter().flat_map(|g| &g.exes) {
            let same = candidate
                .file_name()
                .is_some_and(|n| n.to_string_lossy().to_lowercase() == *file_name);
            if same {
                push(candidate, MatchReason::SameFileName);
            }
        }
    }
    let wanted = normalize_name(name);
    if wanted.len() >= 3 {
        for game in games {
            let have = normalize_name(&game.name);
            let similar = have == wanted
                || (have.len() >= 3 && (have.contains(&wanted) || wanted.contains(&have)));
            if similar && let Some(best) = game.exes.first() {
                push(best, MatchReason::SimilarName);
            }
        }
    }
    found
}

/// Changes to one shortcut, identified by its key and app ID in the loaded file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Edit {
    pub key: String,
    pub app_id: u32,
    pub name: Option<String>,
    /// New executable; `StartDir` becomes its folder.
    pub exe: Option<PathBuf>,
    pub launch_options: Option<String>,
    pub icon: Option<PathBuf>,
    pub remove: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ManageError {
    #[error("Steam is running; close it and try again")]
    SteamRunning,
    #[error("shortcuts.vdf changed since it was loaded; refresh and try again")]
    Changed,
    #[error(transparent)]
    Shortcuts(#[from] ShortcutsError),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveReport {
    /// Backup of the previous file, if one existed.
    pub backup: Option<PathBuf>,
    pub deleted_art: usize,
    /// Art files that could not be deleted, with the reason. The save itself succeeded.
    pub art_errors: Vec<String>,
}

/// Applies `edits` to the `shortcuts.vdf` at `path` and saves it with a backup.
/// `loaded` is the file's bytes when the edits were made; the save fails with
/// [`ManageError::Changed`] if the file changed since. App IDs are kept. An edited exe or
/// launch options writes both fields as [`launch::stored_command`] returns them. With
/// `delete_art`, the grid files of removed shortcuts are deleted after the save.
pub fn save_edits(
    path: &Path,
    loaded: &[u8],
    edits: &[Edit],
    delete_art: bool,
) -> Result<SaveReport, ManageError> {
    save_edits_with(path, loaded, edits, delete_art, &steam::is_steam_running)
}

fn save_edits_with(
    path: &Path,
    loaded: &[u8],
    edits: &[Edit],
    delete_art: bool,
    steam_running: &dyn Fn() -> bool,
) -> Result<SaveReport, ManageError> {
    if steam_running() {
        return Err(ManageError::SteamRunning);
    }
    if shortcuts::read_bytes(path)? != loaded {
        return Err(ManageError::Changed);
    }
    let mut file = if loaded.is_empty() {
        ShortcutsFile::default()
    } else {
        ShortcutsFile::parse(loaded)?
    };
    let present: Vec<(String, u32, (String, String))> = file
        .shortcuts()
        .iter()
        .map(|s| (s.key.to_owned(), s.app_id, command_of(s)))
        .collect();
    if edits.iter().any(|e| {
        !present
            .iter()
            .any(|(k, id, _)| *k == e.key && *id == e.app_id)
    }) {
        return Err(ManageError::Changed);
    }

    for edit in edits {
        if let Some(name) = &edit.name {
            file.set_field(&edit.key, "appname", name);
        }
        if let Some(exe) = &edit.exe {
            let start_dir = exe.parent().unwrap_or(Path::new(""));
            file.set_field(&edit.key, "StartDir", &quote(start_dir));
        }
        if edit.exe.is_some() || edit.launch_options.is_some() {
            let (_, _, (exe, options)) = present
                .iter()
                .find(|(k, _, _)| *k == edit.key)
                .expect("checked above");
            let exe = edit.exe.as_deref().map_or_else(|| exe.clone(), quote);
            let options = edit.launch_options.as_ref().unwrap_or(options);
            let (exe, options) = launch::stored_command(&exe, options);
            file.set_field(&edit.key, "exe", &exe);
            file.set_field(&edit.key, "LaunchOptions", &options);
        }
        if let Some(icon) = &edit.icon {
            file.set_field(&edit.key, "icon", &icon.display().to_string());
        }
    }
    // Removing renumbers the entries after the removed one, so remove from the end.
    let mut removed: Vec<&Edit> = edits.iter().filter(|e| e.remove).collect();
    removed.sort_by_key(|e| std::cmp::Reverse(e.key.parse::<u32>().unwrap_or(0)));
    for edit in &removed {
        file.remove(&edit.key);
    }

    let kept: HashSet<u32> = file.shortcuts().iter().map(|s| s.app_id).collect();
    let mut report = SaveReport {
        backup: file.save(path)?,
        ..Default::default()
    };
    if delete_art {
        let grid = path.parent().unwrap_or(Path::new(".")).join("grid");
        let ids: HashSet<u32> = removed
            .iter()
            .map(|e| e.app_id)
            .filter(|id| !kept.contains(id))
            .collect();
        for id in ids {
            for art in art::grid_files(&grid, id) {
                match fs::remove_file(&art) {
                    Ok(()) => report.deleted_art += 1,
                    Err(err) => report.art_errors.push(format!("{}: {err}", art.display())),
                }
            }
        }
    }
    Ok(report)
}

/// A backup of shortcuts.vdf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backup {
    pub path: PathBuf,
    /// `YYYY-mm-dd HH:MM:SS` from the file name, or the file name if it has no stamp.
    pub label: String,
    /// `None` when the backup cannot be parsed.
    pub shortcuts: Option<usize>,
}

/// Returns the backups of the `shortcuts.vdf` at `path`, newest first.
pub fn backups(path: &Path) -> Result<Vec<Backup>, ManageError> {
    let files = shortcuts::backup_files(path).map_err(|source| ShortcutsError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(files
        .into_iter()
        .rev()
        .map(|backup| Backup {
            label: backup_label(&backup),
            shortcuts: ShortcutsFile::load(&backup)
                .ok()
                .map(|f| f.shortcuts().len()),
            path: backup,
        })
        .collect())
}

fn backup_label(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // Names look like `shortcuts.vdf.20261025-140200-123.bak`.
    let stamp = name
        .trim_end_matches(".bak")
        .rsplit('.')
        .next()
        .unwrap_or_default();
    if crate::shortcuts::split_stamp(stamp).is_some() {
        format!(
            "{}-{}-{} {}:{}:{}",
            &stamp[0..4],
            &stamp[4..6],
            &stamp[6..8],
            &stamp[9..11],
            &stamp[11..13],
            &stamp[13..15]
        )
    } else {
        name.into_owned()
    }
}

/// Replaces the `shortcuts.vdf` at `path` with `backup`. The current file is backed up
/// first, so a restore can be undone. Returns that backup.
pub fn restore(path: &Path, backup: &Path) -> Result<Option<PathBuf>, ManageError> {
    restore_with(path, backup, &steam::is_steam_running)
}

fn restore_with(
    path: &Path,
    backup: &Path,
    steam_running: &dyn Fn() -> bool,
) -> Result<Option<PathBuf>, ManageError> {
    if steam_running() {
        return Err(ManageError::SteamRunning);
    }
    Ok(ShortcutsFile::load(backup)?.save(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shortcuts::NewShortcut;

    struct Setup {
        dir: tempfile::TempDir,
    }

    impl Setup {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
            }
        }

        fn exe(&self, rel: &str) -> PathBuf {
            let path = self.dir.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"").unwrap();
            dunce::canonicalize(path).unwrap()
        }

        fn vdf(&self) -> PathBuf {
            self.dir.path().join("config/shortcuts.vdf")
        }
    }

    fn add(file: &mut ShortcutsFile, name: &str, exe: &Path, last_played: i32) -> u32 {
        let app_id = file.add(&NewShortcut {
            name: name.into(),
            exe: exe.to_path_buf(),
            start_dir: exe.parent().unwrap().to_path_buf(),
            icon: None,
        });
        let key = (file.shortcuts().len() - 1).to_string();
        // LastPlayTime is an int32 field; rewrite the whole entry through bytes.
        let mut root = crate::vdf_binary::parse(&file.to_bytes()).unwrap();
        if let Some(crate::vdf_binary::Value::Object(entries)) = root.get_mut("shortcuts")
            && let Some(crate::vdf_binary::Value::Object(entry)) = entries.get_mut(&key)
            && let Some(slot) = entry.get_mut("LastPlayTime")
        {
            *slot = crate::vdf_binary::Value::Int32(last_played);
        }
        *file = ShortcutsFile::parse(&crate::vdf_binary::write(&root)).unwrap();
        app_id
    }

    #[test]
    fn inspect_flags_broken_paths_and_duplicates_but_not_commands() {
        let s = Setup::new();
        let game = s.exe("Game/game.exe");
        let mut file = ShortcutsFile::default();
        add(&mut file, "Old copy", &game, 100);
        add(&mut file, "Played copy", &game, 500);
        add(&mut file, "Gone", &s.dir.path().join("Gone/gone.exe"), 0);
        file.add(&NewShortcut {
            name: "Flatpak".into(),
            exe: "flatpak".into(),
            start_dir: "".into(),
            icon: None,
        });

        let states: Vec<(String, State)> = inspect(&file)
            .into_iter()
            .map(|e| (e.name, e.state))
            .collect();
        assert_eq!(
            states,
            [
                ("Old copy".into(), State::Duplicate),
                ("Played copy".into(), State::Ok),
                ("Gone".into(), State::Broken),
                ("Flatpak".into(), State::Ok),
            ]
        );
    }

    #[test]
    fn inspect_keeps_shortcuts_with_other_game_args_apart() {
        let s = Setup::new();
        let heroic = s.exe("bin/heroic");
        let mut file = ShortcutsFile::default();
        add(&mut file, "Rocket League", &heroic, 100);
        add(&mut file, "Scourgebringer", &heroic, 200);
        add(&mut file, "Scourgebringer copy", &heroic, 300);
        let options = [
            r#"--no-gui --no-sandbox "heroic://launch/legendary/Sugar""#,
            r#"--no-gui --no-sandbox "heroic://launch/legendary/bf36""#,
            r#"gamemoderun %command%  --no-gui --no-sandbox "heroic://launch/legendary/bf36""#,
        ];
        for (key, value) in options.iter().enumerate() {
            assert!(file.set_field(&key.to_string(), "LaunchOptions", value));
        }

        let states: Vec<State> = inspect(&file).into_iter().map(|e| e.state).collect();
        assert_eq!(states, [State::Ok, State::Duplicate, State::Ok]);
    }

    #[test]
    fn sync_wrapper_is_saved_in_this_systems_form_and_read_back() {
        let s = Setup::new();
        let game = s.exe("Game/game.exe");
        let program = s.exe("Tools/steamshelve.exe");
        let mut file = ShortcutsFile::default();
        let id = add(&mut file, "Game", &game, 0);
        file.save(&s.vdf()).unwrap();
        let loaded = fs::read(s.vdf()).unwrap();
        let options = format!("{} run game -- %command% -x", quote(&program));
        let edits = [Edit {
            key: "0".into(),
            app_id: id,
            launch_options: Some(options.clone()),
            ..Default::default()
        }];
        save_edits_with(&s.vdf(), &loaded, &edits, false, &|| false).unwrap();

        let file = ShortcutsFile::load(&s.vdf()).unwrap();
        let stored = &file.shortcuts()[0];
        let expected = launch::stored_command(&quote(&game), &options);
        assert_eq!(
            (stored.exe.to_owned(), stored.launch_options.to_owned()),
            expected
        );
        assert_eq!(stored.start_dir, quote(game.parent().unwrap()));
        let entry = &inspect(&file)[0];
        assert_eq!(entry.exe, game.display().to_string());
        assert_eq!(entry.launch_options, options);
        assert_eq!(entry.state, State::Ok);
        assert!(!entry.restore_command);

        // The other system's form is read the same and marked for a rewrite.
        let mut other = file.clone();
        let (exe, stored_options) = if cfg!(windows) {
            (quote(&game), options.clone())
        } else {
            (
                quote(&program),
                format!("run game --game {} -- %command% -x", quote(&game)),
            )
        };
        other.set_field("0", "exe", &exe);
        other.set_field("0", "LaunchOptions", &stored_options);
        let entry = &inspect(&other)[0];
        assert_eq!(entry.exe, game.display().to_string());
        assert_eq!(entry.launch_options, options);
        assert!(entry.restore_command);
    }

    #[test]
    fn relink_candidates_prefer_same_file_name() {
        let games = vec![
            FoundGame {
                name: "Celeste".into(),
                dir: "/g/Celeste".into(),
                exes: vec!["/g/Celeste/Celeste".into()],
            },
            FoundGame {
                name: "Celeste Classic".into(),
                dir: "/g/Celeste Classic".into(),
                exes: vec!["/g/Celeste Classic/celeste.x86_64".into()],
            },
            FoundGame {
                name: "Other".into(),
                dir: "/g/Other".into(),
                exes: vec!["/g/Other/other".into()],
            },
        ];
        let found = relink_candidates("Celeste", "/old/Celeste/Celeste", &games);
        assert_eq!(
            found,
            [
                RelinkCandidate {
                    exe: "/g/Celeste/Celeste".into(),
                    reason: MatchReason::SameFileName
                },
                RelinkCandidate {
                    exe: "/g/Celeste Classic/celeste.x86_64".into(),
                    reason: MatchReason::SimilarName
                },
            ]
        );
    }

    #[test]
    fn save_edits_renames_relinks_and_removes_keeping_app_ids() {
        let s = Setup::new();
        let a = s.exe("A/a.exe");
        let b = s.exe("B/b.exe");
        let moved = s.exe("B2/b.exe");
        let c = s.exe("C/c.exe");
        let mut file = ShortcutsFile::default();
        let id_a = add(&mut file, "A", &a, 0);
        let id_b = add(&mut file, "B", &b, 0);
        let id_c = add(&mut file, "C", &c, 0);
        file.save(&s.vdf()).unwrap();
        let loaded = fs::read(s.vdf()).unwrap();

        let edits = [
            Edit {
                key: "0".into(),
                app_id: id_a,
                remove: true,
                ..Default::default()
            },
            Edit {
                key: "1".into(),
                app_id: id_b,
                name: Some("B renamed".into()),
                exe: Some(moved.clone()),
                launch_options: Some("-x".into()),
                icon: Some("/grid/1_icon.png".into()),
                ..Default::default()
            },
        ];
        let report = save_edits_with(&s.vdf(), &loaded, &edits, false, &|| false).unwrap();
        assert!(report.backup.is_some());

        let file = ShortcutsFile::load(&s.vdf()).unwrap();
        let shortcuts = file.shortcuts();
        assert_eq!(shortcuts.len(), 2);
        assert_eq!(shortcuts[0].app_id, id_b);
        assert_eq!(shortcuts[0].name, "B renamed");
        assert_eq!(shortcuts[0].exe, quote(&moved));
        assert_eq!(shortcuts[0].start_dir, quote(moved.parent().unwrap()));
        assert_eq!(shortcuts[0].launch_options, "-x");
        assert_eq!(shortcuts[0].icon, "/grid/1_icon.png");
        assert_eq!(shortcuts[1].app_id, id_c);
        assert_eq!(shortcuts[1].key, "1");
    }

    #[test]
    fn save_edits_refuses_changed_file_and_running_steam() {
        let s = Setup::new();
        let a = s.exe("A/a.exe");
        let mut file = ShortcutsFile::default();
        let id = add(&mut file, "A", &a, 0);
        file.save(&s.vdf()).unwrap();
        let loaded = fs::read(s.vdf()).unwrap();
        let edit = [Edit {
            key: "0".into(),
            app_id: id,
            name: Some("B".into()),
            ..Default::default()
        }];

        assert!(matches!(
            save_edits_with(&s.vdf(), &loaded, &edit, false, &|| true),
            Err(ManageError::SteamRunning)
        ));
        let stale = [loaded.clone(), vec![0]].concat();
        assert!(matches!(
            save_edits_with(&s.vdf(), &stale, &edit, false, &|| false),
            Err(ManageError::Changed)
        ));
        let wrong_id = [Edit {
            app_id: id ^ 1,
            ..edit[0].clone()
        }];
        assert!(matches!(
            save_edits_with(&s.vdf(), &loaded, &wrong_id, false, &|| false),
            Err(ManageError::Changed)
        ));
        assert_eq!(fs::read(s.vdf()).unwrap(), loaded);
    }

    #[test]
    fn save_edits_deletes_art_of_removed_shortcuts_when_asked() {
        let s = Setup::new();
        let a = s.exe("A/a.exe");
        let mut file = ShortcutsFile::default();
        let id = add(&mut file, "A", &a, 0);
        file.save(&s.vdf()).unwrap();
        let loaded = fs::read(s.vdf()).unwrap();
        let grid = s.vdf().parent().unwrap().join("grid");
        fs::create_dir_all(&grid).unwrap();
        fs::write(grid.join(format!("{id}p.png")), b"x").unwrap();
        fs::write(grid.join(format!("{id}_icon.ico")), b"x").unwrap();
        fs::write(grid.join("999p.png"), b"x").unwrap();

        let edit = [Edit {
            key: "0".into(),
            app_id: id,
            remove: true,
            ..Default::default()
        }];
        let report = save_edits_with(&s.vdf(), &loaded, &edit, true, &|| false).unwrap();
        assert_eq!(report.deleted_art, 2);
        assert!(grid.join("999p.png").exists());
    }

    #[test]
    fn removing_a_duplicate_keeps_the_art_of_the_copy_that_stays() {
        let s = Setup::new();
        let a = s.exe("A/a.exe");
        let mut file = ShortcutsFile::default();
        let id = add(&mut file, "A", &a, 0);
        assert_eq!(add(&mut file, "A", &a, 0), id);
        file.save(&s.vdf()).unwrap();
        let loaded = fs::read(s.vdf()).unwrap();
        let grid = s.vdf().parent().unwrap().join("grid");
        fs::create_dir_all(&grid).unwrap();
        fs::write(grid.join(format!("{id}p.png")), b"x").unwrap();

        let edit = [Edit {
            key: "1".into(),
            app_id: id,
            remove: true,
            ..Default::default()
        }];
        let report = save_edits_with(&s.vdf(), &loaded, &edit, true, &|| false).unwrap();
        assert_eq!(report.deleted_art, 0);
        assert!(grid.join(format!("{id}p.png")).exists());
    }

    #[test]
    fn backups_are_listed_newest_first_and_restore_backs_up_current() {
        let s = Setup::new();
        let a = s.exe("A/a.exe");
        let mut file = ShortcutsFile::default();
        file.save(&s.vdf()).unwrap();
        add(&mut file, "A", &a, 0);
        file.save(&s.vdf()).unwrap();

        let list = backups(&s.vdf()).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].shortcuts, Some(0));
        assert_eq!(list[0].label.len(), "2026-10-25 14:02:00".len());

        let undo = restore_with(&s.vdf(), &list[0].path, &|| false).unwrap();
        assert!(undo.is_some());
        assert!(
            ShortcutsFile::load(&s.vdf())
                .unwrap()
                .shortcuts()
                .is_empty()
        );
        assert_eq!(backups(&s.vdf()).unwrap()[0].shortcuts, Some(1));
    }
}
