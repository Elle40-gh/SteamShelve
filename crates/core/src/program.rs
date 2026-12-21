//! Stores the program path used by Steam shortcuts.

use std::io;
use std::path::{Path, PathBuf};

use crate::apply::ApplyError;
use crate::art::{self, ArtKind};
use crate::shortcuts::{self, NewShortcut, ShortcutsFile};

const ICON: &[u8] = include_bytes!("../../../assets/steamshelve.png");

#[derive(Debug, thiserror::Error)]
pub enum ShortcutError {
    #[error("SteamShelve executable is missing: {}. Reinstall SteamShelve", .0.display())]
    MissingProgram(PathBuf),
    #[error(transparent)]
    Apply(#[from] ApplyError),
    #[error("Cannot write SteamShelve art: {0}. Check folder permissions and retry")]
    Art(#[from] io::Error),
    #[error("SteamShelve shortcut is missing. Add it to Steam first")]
    MissingShortcut,
}

/// Returns whether a shortcut launches `program`.
pub fn has_shortcut(file: &ShortcutsFile, program: &Path) -> bool {
    shortcut_app_id(file, program).is_some()
}

/// Returns the app ID of the shortcut that opens `program`. Skips game shortcuts that
/// store `program` as `exe` to run the save sync wrapper, as on Windows.
fn shortcut_app_id(file: &ShortcutsFile, program: &Path) -> Option<u32> {
    let key = crate::plan::path_key(program);
    file.shortcuts()
        .into_iter()
        .find(|shortcut| {
            crate::plan::path_key(Path::new(shortcuts::unquote(shortcut.exe))) == key
                && crate::launch::game_command(
                    shortcut.exe,
                    shortcut.launch_options,
                    shortcut.start_dir,
                )
                .is_none()
        })
        .map(|shortcut| shortcut.app_id)
}

/// Applies bundled artwork to the existing shortcut and backs up replaced files.
pub fn apply_shortcut_art(path: &Path, program: &Path) -> Result<(), ShortcutError> {
    let file = ShortcutsFile::load(path).map_err(ApplyError::from)?;
    let app_id = shortcut_app_id(&file, program).ok_or(ShortcutError::MissingShortcut)?;
    write_shortcut_art(&grid_path(path), app_id, true)
}

fn grid_path(path: &Path) -> PathBuf {
    path.parent().unwrap_or(Path::new(".")).join("grid")
}

fn write_shortcut_art(grid: &Path, app_id: u32, replace: bool) -> Result<(), ShortcutError> {
    std::fs::create_dir_all(grid)?;
    for (kind, bytes) in [
        (
            ArtKind::Portrait,
            include_bytes!("../../../assets/steamshelve-portrait.png").as_slice(),
        ),
        (
            ArtKind::Wide,
            include_bytes!("../../../assets/steamshelve-wide.png").as_slice(),
        ),
        (
            ArtKind::Hero,
            include_bytes!("../../../assets/steamshelve-hero.png").as_slice(),
        ),
        (
            ArtKind::Logo,
            include_bytes!("../../../assets/steamshelve-logo.png").as_slice(),
        ),
        (ArtKind::Icon, ICON),
    ] {
        art::write_bundled(grid, app_id, kind, bytes, replace)?;
    }
    Ok(())
}

/// Adds SteamShelve to `path`. Returns false when its shortcut already exists.
/// Keeps the program's symlink path so AppImage updates keep working.
pub fn add_to_steam(path: &Path, program: &Path) -> Result<bool, ShortcutError> {
    add_to_steam_with(path, program, &crate::steam::is_steam_running)
}

fn add_to_steam_with(
    path: &Path,
    program: &Path,
    steam_running: &dyn Fn() -> bool,
) -> Result<bool, ShortcutError> {
    if steam_running() {
        return Err(ApplyError::SteamRunning.into());
    }
    let (mut file, loaded) = ShortcutsFile::load_with_bytes(path).map_err(ApplyError::from)?;
    if has_shortcut(&file, program) {
        return Ok(false);
    }
    if !program.is_file() || !program.is_absolute() {
        return Err(ShortcutError::MissingProgram(program.to_path_buf()));
    }
    let grid = grid_path(path);
    std::fs::create_dir_all(&grid)?;
    let icon = grid.join("steamshelve.png");
    if !icon.exists() {
        use std::io::Write;
        let mut temp = tempfile::NamedTempFile::new_in(&grid)?;
        temp.write_all(ICON)?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(&icon).map_err(|e| e.error)?;
    }
    let app_id = file.add(&NewShortcut {
        name: "SteamShelve".into(),
        exe: program.to_path_buf(),
        start_dir: program.parent().unwrap().to_path_buf(),
        icon: Some(icon),
    });
    if steam_running() {
        return Err(ApplyError::SteamRunning.into());
    }
    if shortcuts::read_bytes(path).map_err(ApplyError::from)? != loaded {
        return Err(ApplyError::Changed.into());
    }
    file.save(path).map_err(ApplyError::from)?;
    write_shortcut_art(&grid, app_id, false)?;
    Ok(true)
}

/// File name of the link to the AppImage in the data folder.
pub const LINK_NAME: &str = "steamshelve";

/// Returns the wrapper path. Uses the installed AppImage when present, else `appimage`.
/// Updates the data folder link and returns it. Returns the target if the link fails,
/// and `exe` outside an AppImage.
pub fn stable_path(appimage: Option<&Path>, exe: &Path, data_dir: Option<&Path>) -> PathBuf {
    let Some(appimage) = appimage else {
        return exe.to_path_buf();
    };
    let installed = data_dir.map(|dir| dir.join(crate::appimage::IMAGE_PATH));
    let target = installed
        .as_deref()
        .filter(|p| p.is_file())
        .unwrap_or(appimage);
    match data_dir.map(|dir| update_link(target, &dir.join(LINK_NAME))) {
        Some(Ok(link)) => link,
        _ => target.to_path_buf(),
    }
}

/// Points the symlink `link` at `target` through a temp link and a rename. Leaves
/// `link` unchanged when it already points at `target`. Refuses to replace a file
/// that is not a symlink.
#[cfg(unix)]
pub fn update_link(target: &Path, link: &Path) -> io::Result<PathBuf> {
    match std::fs::symlink_metadata(link) {
        Ok(meta) if !meta.file_type().is_symlink() => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} exists and is not a link", link.display()),
            ));
        }
        Ok(_) if std::fs::read_link(link)? == target => return Ok(link.to_path_buf()),
        _ => {}
    }
    let dir = link
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "link has no folder"))?;
    std::fs::create_dir_all(dir)?;
    let temp = dir.join(format!(".{LINK_NAME}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&temp);
    std::os::unix::fs::symlink(target, &temp)?;
    std::fs::rename(&temp, link).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })?;
    Ok(link.to_path_buf())
}

/// Returns an error: AppImages exist only on Linux.
#[cfg(not(unix))]
pub fn update_link(_target: &Path, _link: &Path) -> io::Result<PathBuf> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "links are used only on Linux",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn outside_an_appimage_the_exe_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let exe = Path::new("/opt/steamshelve/steamshelve");
        assert_eq!(stable_path(None, exe, Some(dir.path())), exe);
        assert!(!dir.path().join(LINK_NAME).exists());
    }

    #[test]
    fn link_follows_the_newest_appimage() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("SteamShelve-0.4.0.AppImage");
        let new = dir.path().join("SteamShelve-0.5.0.AppImage");
        let data = dir.path().join("data");
        let link = data.join(LINK_NAME);
        let exe = Path::new("/tmp/.mount_x/steamshelve");

        assert_eq!(stable_path(Some(&old), exe, Some(&data)), link);
        assert_eq!(std::fs::read_link(&link).unwrap(), old);
        assert_eq!(stable_path(Some(&old), exe, Some(&data)), link);
        assert_eq!(stable_path(Some(&new), exe, Some(&data)), link);
        assert_eq!(std::fs::read_link(&link).unwrap(), new);
        let names: Vec<_> = std::fs::read_dir(&data).unwrap().collect();
        assert_eq!(names.len(), 1);
    }

    #[test]
    fn opening_a_download_keeps_the_wrapper_on_the_installed_copy() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join(crate::appimage::IMAGE_PATH);
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        std::fs::write(&installed, b"appimage").unwrap();
        let download = dir.path().join("download.AppImage");
        let link = stable_path(Some(&download), Path::new("/tmp/exe"), Some(dir.path()));
        assert_eq!(std::fs::read_link(link).unwrap(), installed);
    }

    #[test]
    fn a_file_in_place_of_the_link_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let appimage = dir.path().join("SteamShelve.AppImage");
        std::fs::write(dir.path().join(LINK_NAME), "mine").unwrap();
        let exe = Path::new("/tmp/.mount_x/steamshelve");
        assert_eq!(
            stable_path(Some(&appimage), exe, Some(dir.path())),
            appimage
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(LINK_NAME)).unwrap(),
            "mine"
        );
    }

    #[test]
    fn without_a_data_folder_the_appimage_is_used() {
        let appimage = Path::new("/home/u/SteamShelve.AppImage");
        let exe = Path::new("/tmp/.mount_x/steamshelve");
        assert_eq!(stable_path(Some(appimage), exe, None), appimage);
    }
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn adds_once_and_preserves_existing_entries() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("steamshelve");
        std::fs::write(&program, b"exe").unwrap();
        let path = dir.path().join("shortcuts.vdf");
        let mut file = ShortcutsFile::default();
        file.add(&NewShortcut {
            name: "Game".into(),
            exe: dir.path().join("game"),
            start_dir: dir.path().to_path_buf(),
            icon: None,
        });
        file.set_field("0", "custom", "kept");
        file.save(&path).unwrap();
        let original = std::fs::read(&path).unwrap();
        assert!(add_to_steam_with(&path, &program, &|| false).unwrap());
        let added = ShortcutsFile::load(&path).unwrap();
        assert_eq!(added.shortcuts().len(), 2);
        assert_eq!(added.shortcuts()[1].name, "SteamShelve");
        let grid = grid_path(&path);
        assert!(art::missing_kinds(&grid, added.shortcuts()[1].app_id).is_empty());
        let icon = dir.path().join("grid").join("steamshelve.png");
        assert_eq!(added.shortcuts()[1].icon, icon.to_str().unwrap());
        assert_eq!(
            std::fs::read(icon).unwrap(),
            include_bytes!("../../../assets/steamshelve.png")
        );
        let mut restored = added.clone();
        restored.remove("1");
        assert_eq!(restored.to_bytes(), original);
        assert!(
            shortcuts::backup_files(&path)
                .unwrap()
                .iter()
                .any(|backup| { std::fs::read(backup).unwrap() == original })
        );
        let bytes = std::fs::read(&path).unwrap();
        assert!(!add_to_steam_with(&path, &program, &|| false).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn a_game_shortcut_that_runs_the_wrapper_is_not_the_steamshelve_shortcut() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("steamshelve");
        std::fs::write(&program, b"exe").unwrap();
        let path = dir.path().join("shortcuts.vdf");
        let mut file = ShortcutsFile::default();
        file.add(&NewShortcut {
            name: "Game".into(),
            exe: program.clone(),
            start_dir: dir.path().to_path_buf(),
            icon: None,
        });
        let game = dir.path().join("game.exe");
        file.set_field(
            "0",
            "LaunchOptions",
            &format!("run sync-1 --game \"{}\" -- %command%", game.display()),
        );
        file.save(&path).unwrap();
        assert!(!has_shortcut(&file, &program));
        assert!(matches!(
            apply_shortcut_art(&path, &program),
            Err(ShortcutError::MissingShortcut)
        ));
        assert!(!grid_path(&path).exists());

        assert!(add_to_steam_with(&path, &program, &|| false).unwrap());
        let added = ShortcutsFile::load(&path).unwrap();
        assert_eq!(added.shortcuts().len(), 2);
        assert!(has_shortcut(&added, &program));
        assert_eq!(
            shortcut_app_id(&added, &program),
            Some(added.shortcuts()[1].app_id)
        );
    }

    #[test]
    fn applies_bundled_art_to_the_existing_app_id() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("steamshelve");
        std::fs::write(&program, b"exe").unwrap();
        let path = dir.path().join("shortcuts.vdf");
        let mut file = ShortcutsFile::default();
        let id = file.add(&NewShortcut {
            name: "SteamShelve".into(),
            exe: program.clone(),
            start_dir: dir.path().to_path_buf(),
            icon: None,
        });
        file.set_field("0", "appname", "Renamed");
        file.save(&path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let grid = grid_path(&path);
        std::fs::create_dir(&grid).unwrap();
        let portrait = include_bytes!("../../../assets/steamshelve-portrait.png");
        let png = grid.join(format!("{id}p.png"));
        std::fs::write(&png, portrait).unwrap();
        let wrong = grid.join(format!("{id}p.jpg"));
        std::fs::write(&wrong, b"old art").unwrap();

        apply_shortcut_art(&path, &program).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(!wrong.exists());
        assert_eq!(std::fs::read(png).unwrap(), portrait);
        let backup = std::fs::read_dir(grid.join(art::BACKUP_DIR))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "jpg"))
            .unwrap();
        assert_eq!(std::fs::read(backup).unwrap(), b"old art");
    }

    #[test]
    fn refuses_a_missing_program() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shortcuts.vdf");
        assert!(matches!(
            add_to_steam_with(&path, &dir.path().join("missing"), &|| false),
            Err(ShortcutError::MissingProgram(_))
        ));
        assert!(!path.exists());
    }

    #[test]
    fn refuses_when_steam_starts_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("steamshelve");
        std::fs::write(&program, b"exe").unwrap();
        let path = dir.path().join("shortcuts.vdf");
        for starts_later in [false, true] {
            let calls = Cell::new(0);
            let result = add_to_steam_with(&path, &program, &|| {
                calls.set(calls.get() + 1);
                !starts_later || calls.get() > 1
            });
            assert!(matches!(
                result,
                Err(ShortcutError::Apply(ApplyError::SteamRunning))
            ));
            assert!(!path.exists());
        }
    }

    #[test]
    fn refuses_a_changed_shortcuts_file() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("steamshelve");
        std::fs::write(&program, b"exe").unwrap();
        let path = dir.path().join("shortcuts.vdf");
        let calls = Cell::new(0);
        let result = add_to_steam_with(&path, &program, &|| {
            calls.set(calls.get() + 1);
            if calls.get() == 2 {
                std::fs::write(&path, b"changed").unwrap();
            }
            false
        });
        assert!(matches!(
            result,
            Err(ShortcutError::Apply(ApplyError::Changed))
        ));
        assert_eq!(std::fs::read(path).unwrap(), b"changed");
    }

    #[cfg(unix)]
    #[test]
    fn stores_the_stable_link_and_detects_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("SteamShelve.AppImage");
        std::fs::write(&image, b"exe").unwrap();
        let link = update_link(&image, &dir.path().join(LINK_NAME)).unwrap();
        let path = dir.path().join("shortcuts.vdf");
        assert!(add_to_steam_with(&path, &link, &|| false).unwrap());
        let file = ShortcutsFile::load(&path).unwrap();
        assert_eq!(file.shortcuts()[0].exe, shortcuts::quote(&link));
        assert!(!add_to_steam_with(&path, &image, &|| false).unwrap());
    }
}
