//! Installs an AppImage and an application menu entry for the current user.

use std::io;
use std::path::{Path, PathBuf};

/// Relative path of the installed AppImage within the SteamShelve data folder.
pub const IMAGE_PATH: &str = "appimage/SteamShelve.AppImage";

/// Returns the AppImage path on Linux, or `None` for other launches.
#[cfg(target_os = "linux")]
pub fn path() -> Option<PathBuf> {
    launch_path(
        std::env::var_os("APPIMAGE").map(PathBuf::from),
        std::env::var_os("APPDIR").map(PathBuf::from),
        &std::env::current_exe().ok()?,
    )
}

#[cfg(target_os = "linux")]
fn launch_path(image: Option<PathBuf>, appdir: Option<PathBuf>, exe: &Path) -> Option<PathBuf> {
    let image = image.filter(|p| !p.as_os_str().is_empty())?;
    let appdir = dunce::canonicalize(appdir?).ok()?;
    let exe = dunce::canonicalize(exe).ok()?;
    exe.starts_with(appdir).then_some(image)
}

#[cfg(not(target_os = "linux"))]
pub fn path() -> Option<PathBuf> {
    None
}

/// Holds the source file and per-user install paths.
#[derive(Clone)]
pub struct Installation {
    pub source: PathBuf,
    pub image: PathBuf,
    applications: Vec<PathBuf>,
    menu_installed: bool,
    #[cfg(target_os = "linux")]
    data: PathBuf,
    #[cfg(target_os = "linux")]
    desktop: PathBuf,
    #[cfg(target_os = "linux")]
    icon: PathBuf,
}

impl Installation {
    /// Returns install paths for the current AppImage launch.
    pub fn current() -> Option<Self> {
        let source = path()?;
        let data_home = dirs::data_dir()?;
        let mut applications = vec![data_home.join("applications")];
        let system = std::env::var_os("XDG_DATA_DIRS")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        applications.extend(
            std::env::split_paths(&system)
                .filter(|p| p.is_absolute())
                .map(|p| p.join("applications")),
        );
        Some(Self::in_directories(source, &data_home, applications))
    }

    /// Builds install paths under `data_home`.
    pub fn in_data(source: PathBuf, data_home: &Path) -> Self {
        Self::in_directories(source, data_home, vec![data_home.join("applications")])
    }

    fn in_directories(source: PathBuf, data_home: &Path, applications: Vec<PathBuf>) -> Self {
        let data = data_home.join("steamshelve");
        let menu_installed = has_menu_entry(&source, &applications);
        Self {
            applications,
            menu_installed,
            source,
            image: data.join(IMAGE_PATH),
            #[cfg(target_os = "linux")]
            desktop: data_home.join("applications/steamshelve.desktop"),
            #[cfg(target_os = "linux")]
            icon: data.join("steamshelve.png"),
            #[cfg(target_os = "linux")]
            data,
        }
    }

    /// Returns whether this launch uses the installed copy or has an application menu entry.
    pub fn installed(&self) -> bool {
        self.menu_installed || self.own_copy()
    }

    fn own_copy(&self) -> bool {
        crate::plan::path_key(&self.source) == crate::plan::path_key(&self.image)
    }

    /// Returns whether to offer installation on startup.
    pub fn should_prompt(&self, dismissed: bool) -> bool {
        !dismissed && !self.installed() && self.source.is_file()
    }

    /// Copies the AppImage, writes its menu entry and icon, and updates the wrapper link.
    /// Replaces files through temp files and renames. Leaves the source file in place.
    /// Refuses to replace another installation's menu entry.
    pub fn install(&self) -> io::Result<PathBuf> {
        if !self.own_copy() && has_menu_entry(&self.source, &self.applications) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "AppImage already has an application menu entry",
            ));
        }
        self.install_files()
    }

    #[cfg(target_os = "linux")]
    fn install_files(&self) -> io::Result<PathBuf> {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        if self.desktop.exists()
            && !read_menu(&self.desktop)
                .and_then(|text| menu_executable(&text))
                .is_some_and(|p| crate::plan::path_key(&p) == crate::plan::path_key(&self.image))
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "application menu entry belongs to another installation",
            ));
        }
        let link = self.data.join(crate::program::LINK_NAME);
        for (path, symlink) in [(&link, true), (&self.image, false)] {
            match std::fs::symlink_metadata(path) {
                Ok(meta)
                    if (symlink && !meta.file_type().is_symlink())
                        || (!symlink && !meta.is_file()) =>
                {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("{} is in use by another file", path.display()),
                    ));
                }
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        let desktop = self.desktop_entry()?;
        std::fs::create_dir_all(self.image.parent().unwrap())?;
        std::fs::create_dir_all(self.desktop.parent().unwrap())?;
        let image = tempfile::NamedTempFile::new_in(self.image.parent().unwrap())?;
        std::fs::copy(&self.source, image.path())?;
        image
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o755))?;
        image.as_file().sync_all()?;
        let mut icon = tempfile::NamedTempFile::new_in(&self.data)?;
        icon.write_all(include_bytes!("../../../assets/steamshelve.png"))?;
        icon.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o644))?;
        icon.as_file().sync_all()?;
        let mut entry = tempfile::NamedTempFile::new_in(self.desktop.parent().unwrap())?;
        entry.write_all(desktop.as_bytes())?;
        entry
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o644))?;
        entry.as_file().sync_all()?;
        image.persist(&self.image).map_err(|e| e.error)?;
        icon.persist(&self.icon).map_err(|e| e.error)?;
        entry.persist(&self.desktop).map_err(|e| e.error)?;
        crate::program::update_link(&self.image, &link)
    }

    #[cfg(not(target_os = "linux"))]
    fn install_files(&self) -> io::Result<PathBuf> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "AppImage installation requires Linux",
        ))
    }

    #[cfg(target_os = "linux")]
    fn desktop_entry(&self) -> io::Result<String> {
        let image = self.image.to_str().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "install path is not UTF-8")
        })?;
        if image.contains('=') || image.chars().any(char::is_control) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "install path contains unsupported characters",
            ));
        }
        // Desktop entries decode value escapes before command quoting and field codes.
        let mut exec = String::from("\"");
        for c in image.chars() {
            match c {
                '\\' => exec.push_str("\\\\\\\\"),
                '"' | '`' | '$' => {
                    exec.push_str("\\\\");
                    exec.push(c);
                }
                '%' => exec.push_str("%%"),
                _ => exec.push(c),
            }
        }
        exec.push('"');
        let icon = self
            .icon
            .to_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "icon path is not UTF-8"))?
            .replace('\\', "\\\\");
        Ok(include_str!("../../../packaging/linux/steamshelve.desktop")
            .replace("Exec=steamshelve\n", &format!("Exec={exec}\n"))
            .replace("Icon=steamshelve\n", &format!("Icon={icon}\n")))
    }
}

fn has_menu_entry(source: &Path, applications: &[PathBuf]) -> bool {
    use std::collections::HashSet;

    let key = crate::plan::path_key(source);
    let mut remaining = 4096usize;
    let mut seen = HashSet::new();
    for root in applications {
        let mut pending = vec![(root.clone(), 0)];
        while let Some((dir, depth)) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries {
                if remaining == 0 {
                    return false;
                }
                remaining -= 1;
                let Ok(entry) = entry else { continue };
                let path = entry.path();
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    if depth < 4 {
                        pending.push((path, depth + 1));
                    }
                    continue;
                }
                if path.extension().is_none_or(|e| e != "desktop") {
                    continue;
                }
                let id = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('/', "-");
                if !seen.insert(id) {
                    continue;
                }
                let Some(text) = read_menu(&path) else {
                    continue;
                };
                if menu_executable(&text).is_some_and(|p| crate::plan::path_key(&p) == key) {
                    return true;
                }
            }
        }
    }
    false
}

fn read_menu(path: &Path) -> Option<String> {
    use std::io::Read;
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 65_536 {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(65_537)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= 65_536).then_some(text)
}

fn menu_executable(text: &str) -> Option<PathBuf> {
    let mut active = false;
    let mut application = false;
    let mut hidden = false;
    let mut exec = None;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            if active {
                break;
            }
            active = line == "[Desktop Entry]";
        } else if active && let Some((key, value)) = line.split_once('=') {
            match key.trim() {
                "Type" => application = value.trim() == "Application",
                "Hidden" | "NoDisplay" => hidden |= value.trim() == "true",
                "Exec" => exec = Some(value.trim()),
                _ => {}
            }
        }
    }
    if !application || hidden {
        return None;
    }
    let decoded = desktop_value(exec?)?;
    let mut chars = decoded.chars().peekable();
    let quoted = chars.peek() == Some(&'"');
    if quoted {
        chars.next();
    }
    let mut path = String::new();
    let mut closed = !quoted;
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted => {
                closed = true;
                break;
            }
            c if !quoted && c.is_whitespace() => break,
            '\\' if quoted => {
                let c = chars.next()?;
                if !matches!(c, '"' | '`' | '$' | '\\') {
                    return None;
                }
                path.push(c);
            }
            '%' => {
                if chars.next()? != '%' {
                    return None;
                }
                path.push('%');
            }
            _ => path.push(c),
        }
    }
    if !closed || (quoted && chars.peek().is_some_and(|c| !c.is_whitespace())) {
        return None;
    }
    let path = PathBuf::from(path);
    path.is_absolute().then_some(path)
}

fn desktop_value(value: &str) -> Option<String> {
    let mut chars = value.chars();
    let mut decoded = String::new();
    while let Some(c) = chars.next() {
        decoded.push(if c == '\\' {
            match chars.next()? {
                's' => ' ',
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                '\\' => '\\',
                _ => return None,
            }
        } else {
            c
        });
    }
    Some(decoded)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_shelly_menu_entry_suppresses_the_prompt_and_prevents_a_second_copy() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("download.AppImage");
        std::fs::write(&source, b"appimage").unwrap();
        let install = Installation::in_data(source.clone(), temp.path());
        std::fs::create_dir_all(install.desktop.parent().unwrap()).unwrap();
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=SteamShelve\nExec=\"{}\"\nTryExec={}\n",
            source.display(),
            source.display()
        );
        std::fs::write(&install.desktop, &entry).unwrap();
        let detected = Installation::in_data(source, temp.path());
        assert!(detected.installed());
        assert!(!detected.should_prompt(false));
        assert!(install.install().is_err());
        assert!(!install.image.exists());
        assert_eq!(std::fs::read_to_string(install.desktop).unwrap(), entry);
    }

    #[test]
    fn a_different_desktop_filename_and_symlink_target_are_detected() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("download.AppImage");
        std::fs::write(&source, []).unwrap();
        let alias = temp.path().join("alias.AppImage");
        std::os::unix::fs::symlink(&source, &alias).unwrap();
        let apps = temp.path().join("system/applications");
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::write(
            apps.join("shelly-steamshelve.desktop"),
            format!(
                "[Desktop Entry]\nType=Application\nExec=\"{}\" --flag %U\n",
                alias.display()
            ),
        )
        .unwrap();
        let install = Installation::in_directories(source, temp.path(), vec![apps]);
        assert!(!install.should_prompt(false));
        assert!(install.installed());
    }

    #[test]
    fn hidden_and_unrelated_entries_do_not_suppress_the_prompt() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("download.AppImage");
        std::fs::write(&source, []).unwrap();
        let apps = temp.path().join("applications");
        std::fs::create_dir(&apps).unwrap();
        for extra in ["Hidden=true\n", "NoDisplay=true\n"] {
            std::fs::write(
                apps.join("hidden.desktop"),
                format!(
                    "[Desktop Entry]\nType=Application\nExec=\"{}\"\n{extra}",
                    source.display()
                ),
            )
            .unwrap();
            assert!(Installation::in_data(source.clone(), temp.path()).should_prompt(false));
        }
        std::fs::write(
            apps.join("unrelated.desktop"),
            "[Desktop Entry]\nType=Application\nExec=/other/game.AppImage\n",
        )
        .unwrap();
        assert!(Installation::in_data(source, temp.path()).should_prompt(false));
    }

    #[test]
    fn installing_a_new_download_preserves_another_installations_menu_entry() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("new.AppImage");
        std::fs::write(&source, []).unwrap();
        let install = Installation::in_data(source, temp.path());
        std::fs::create_dir_all(install.desktop.parent().unwrap()).unwrap();
        let entry = "[Desktop Entry]\nType=Application\nExec=/other/old.AppImage\n";
        std::fs::write(&install.desktop, entry).unwrap();
        assert!(install.install().is_err());
        assert!(!install.image.exists());
        assert_eq!(std::fs::read_to_string(install.desktop).unwrap(), entry);
    }

    #[test]
    fn a_hidden_user_entry_overrides_a_system_entry_with_the_same_id() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("game.AppImage");
        std::fs::write(&source, []).unwrap();
        let user = temp.path().join("user/applications");
        let system = temp.path().join("system/applications");
        for root in [&user, &system] {
            std::fs::create_dir_all(root).unwrap();
        }
        std::fs::write(user.join("game.desktop"), "[Desktop Entry]\nHidden=true\n").unwrap();
        std::fs::write(
            system.join("game.desktop"),
            format!(
                "[Desktop Entry]\nType=Application\nExec={}\n",
                source.display()
            ),
        )
        .unwrap();
        assert!(!has_menu_entry(&source, &[user, system]));
    }

    #[test]
    fn desktop_commands_use_quoted_paths_and_ignore_action_groups() {
        let install = Installation::in_data("source".into(), Path::new("/home/a $`\"\\%/data"));
        assert_eq!(
            menu_executable(&install.desktop_entry().unwrap()),
            Some(install.image)
        );
        assert_eq!(
            menu_executable(
                "[Desktop Entry]\nType=Application\nExec=/apps/game.AppImage --arg\n[Desktop Action Play]\nExec=/other/game.AppImage\n"
            ),
            Some(PathBuf::from("/apps/game.AppImage"))
        );
        assert!(
            menu_executable("[Desktop Entry]\nType=Application\nExec=\"/apps/game.AppImage\n")
                .is_none()
        );
        assert!(
            menu_executable("[Desktop Entry]\nType=Application\nExec=sh -c /apps/game.AppImage\n")
                .is_none()
        );
    }

    #[test]
    fn only_an_executable_inside_the_appimage_directory_is_detected() {
        let temp = tempfile::tempdir().unwrap();
        let appdir = temp.path().join("appdir");
        std::fs::create_dir(&appdir).unwrap();
        let payload = appdir.join("steamshelve");
        let outside = temp.path().join("steamshelve");
        std::fs::write(&payload, []).unwrap();
        std::fs::write(&outside, []).unwrap();
        let image = Some(temp.path().join("download.AppImage"));
        assert_eq!(
            launch_path(image.clone(), Some(appdir.clone()), &payload),
            image
        );
        assert!(launch_path(image.clone(), Some(appdir.clone()), &outside).is_none());
        assert!(launch_path(None, Some(appdir), &payload).is_none());
        assert!(launch_path(image, None, &payload).is_none());
    }

    #[test]
    fn install_copies_files_and_points_the_wrapper_at_the_copy() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("download.AppImage");
        std::fs::write(&source, b"appimage").unwrap();
        let install = Installation::in_data(source.clone(), &temp.path().join("data home"));
        assert!(install.should_prompt(false));
        assert!(!install.should_prompt(true));
        let link = install.install().unwrap();
        assert_eq!(std::fs::read(&source).unwrap(), b"appimage");
        assert_eq!(std::fs::read(&install.image).unwrap(), b"appimage");
        assert_eq!(std::fs::read_link(link).unwrap(), install.image);
        assert_eq!(
            std::fs::metadata(&install.image)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        let desktop = std::fs::read_to_string(&install.desktop).unwrap();
        assert!(desktop.contains(&format!("Exec=\"{}\"\n", install.image.display())));
        assert!(desktop.contains(&format!("Icon={}\n", install.icon.display())));
        assert!(
            std::fs::read(&install.icon)
                .unwrap()
                .starts_with(b"\x89PNG")
        );
        let installed =
            Installation::in_data(install.image.clone(), &temp.path().join("data home"));
        assert!(!installed.should_prompt(false));
        installed.install().unwrap();
    }

    #[test]
    fn replacing_an_installed_copy_keeps_open_readers_and_source_files() {
        use std::io::Read;
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("download.AppImage");
        std::fs::write(&source, b"old").unwrap();
        let install = Installation::in_data(source.clone(), temp.path());
        install.install().unwrap();
        let mut old = std::fs::File::open(&install.image).unwrap();
        std::fs::write(&source, b"new").unwrap();
        install.install().unwrap();
        let mut bytes = Vec::new();
        old.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"old");
        assert_eq!(std::fs::read(&install.image).unwrap(), b"new");
        assert_eq!(std::fs::read(&source).unwrap(), b"new");
    }

    #[test]
    fn a_wrapper_collision_or_copy_failure_keeps_existing_files() {
        let temp = tempfile::tempdir().unwrap();
        let install = Installation::in_data(temp.path().join("missing"), temp.path());
        std::fs::create_dir_all(&install.data).unwrap();
        let link = install.data.join(crate::program::LINK_NAME);
        std::fs::write(&link, b"mine").unwrap();
        assert!(install.install().is_err());
        assert!(!install.image.exists());
        assert_eq!(std::fs::read(&link).unwrap(), b"mine");
        std::fs::remove_file(link).unwrap();
        std::fs::create_dir_all(install.image.parent().unwrap()).unwrap();
        std::fs::write(&install.image, b"old").unwrap();
        assert!(install.install().is_err());
        assert_eq!(std::fs::read(&install.image).unwrap(), b"old");
        assert!(!install.desktop.exists());
    }

    #[test]
    fn desktop_paths_escape_command_and_value_characters() {
        let install = Installation::in_data("source".into(), Path::new("/home/a $`\"\\%/data"));
        let desktop = install.desktop_entry().unwrap();
        assert!(desktop.contains(
            r#"Exec="/home/a \\$\\`\\"\\\\%%/data/steamshelve/appimage/SteamShelve.AppImage""#
        ));
        assert!(desktop.contains(r#"Icon=/home/a $`"\\%/data/steamshelve/steamshelve.png"#));
        assert!(
            Installation::in_data("source".into(), Path::new("/home/a\nb"))
                .desktop_entry()
                .is_err()
        );
    }
}
