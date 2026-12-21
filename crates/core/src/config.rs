//! Reads and writes the user config file `<config dir>/steamshelve/config.toml`.

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::cloud::StoreKind;
use crate::launch::{self, Preset, PresetKind};

/// Environment variable that overrides the stored SteamGridDB API key.
pub const API_KEY_ENV: &str = "STEAMSHELVE_SGDB_KEY";

const API_KEY_FIELD: &str = "sgdb_api_key";
const STEAM_DIR_FIELD: &str = "steam_dir";
const SCAN_FOLDERS_FIELD: &str = "scan_folders";
const EXCLUDED_EXES_FIELD: &str = "excluded_exes";
const PRESETS_FIELD: &str = "presets";
const SYNC_FIELD: &str = "sync";
const TOUCH_LAYOUT_FIELD: &str = "touch_layout";
const APPIMAGE_PROMPT_FIELD: &str = "appimage_install_dismissed";

/// The settings SteamShelve stores. Unknown keys in the file are kept on save.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    pub api_key: Option<String>,
    pub appimage_install_dismissed: bool,
    pub touch_layout: bool,
    /// Steam install folder; detected when `None`.
    pub steam_dir: Option<PathBuf>,
    /// Folders scanned when the GUI opens.
    pub scan_folders: Vec<PathBuf>,
    /// Executables hidden from the import list.
    pub excluded_exes: Vec<PathBuf>,
    /// Launch option presets; `None` uses [`launch::default_presets`].
    pub presets: Option<Vec<Preset>>,
    /// The `[sync]` table.
    pub sync: SyncSettings,
}

/// Save sync settings. `None` fields use the defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncSettings {
    /// Device name stored with each upload; defaults to the host name.
    pub device: Option<String>,
    /// `None` until a store is set up.
    pub store: Option<StoreKind>,
    /// rclone program; found on `PATH` when `None`.
    pub rclone: Option<PathBuf>,
    /// rclone remote name, such as `gdrive`.
    pub remote: Option<String>,
    /// Local folder of the folder store.
    pub folder: Option<PathBuf>,
    /// Cloud folder inside the remote or local folder; defaults to `SteamShelve`.
    pub cloud_folder: Option<String>,
    /// Revisions and backups kept per game; defaults to 10.
    pub keep: Option<usize>,
    /// When the `run` wrapper shows its status window; defaults to
    /// [`StatusWindow::Always`].
    pub status_window: Option<StatusWindow>,
}

impl SyncSettings {
    pub fn status_window(&self) -> StatusWindow {
        self.status_window.unwrap_or(StatusWindow::Always)
    }
}

/// When the `run` wrapper shows its status window. Questions always open it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusWindow {
    /// On every launch and every close.
    Always,
    /// Only when a sync fails or a question needs an answer.
    Problems,
}

impl StatusWindow {
    /// Returns the window setting named `text` (`always` or `problems`).
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "always" => Some(Self::Always),
            "problems" => Some(Self::Problems),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Problems => "problems",
        }
    }
}

impl Settings {
    /// Returns normalized keys for the stored import exclusions.
    pub fn exclusions(&self) -> Exclusions {
        Exclusions::new(&self.excluded_exes)
    }

    /// Returns whether `exe` is excluded from the import list.
    pub fn is_excluded(&self, exe: &Path) -> bool {
        self.exclusions().contains(exe)
    }

    /// Updates the import exclusion for `exe`.
    pub fn set_excluded(&mut self, exe: &Path, excluded: bool) {
        self.set_excluded_exes(&[exe.to_path_buf()], excluded);
    }

    /// Updates import exclusions for `exes`.
    pub fn set_excluded_exes(&mut self, exes: &[PathBuf], excluded: bool) {
        let keys: HashSet<_> = exes.iter().map(|p| crate::plan::path_key(p)).collect();
        self.excluded_exes
            .retain(|p| !keys.contains(&crate::plan::path_key(p)));
        if excluded {
            let mut stored = HashSet::new();
            self.excluded_exes.extend(
                exes.iter()
                    .filter(|p| stored.insert(crate::plan::path_key(p)))
                    .cloned(),
            );
        }
    }

    /// Returns the stored presets, or the defaults when none are stored.
    pub fn presets(&self) -> Vec<Preset> {
        self.presets.clone().unwrap_or_else(launch::default_presets)
    }
}

/// Stores normalized executable paths for import exclusion checks.
pub struct Exclusions(HashSet<String>);

impl Exclusions {
    /// Builds comparison keys for `exes`.
    pub fn new(exes: &[PathBuf]) -> Self {
        Self(exes.iter().map(|p| crate::plan::path_key(p)).collect())
    }

    /// Returns whether `exe` matches a stored path.
    pub fn contains(&self, exe: &Path) -> bool {
        self.0.contains(&crate::plan::path_key(exe))
    }

    /// Returns whether any executable matches a stored path.
    pub fn contains_any(&self, exes: &[PathBuf]) -> bool {
        exes.iter().any(|p| self.contains(p))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("no config folder found for this user")]
    NoConfigDir,
    #[error("cannot read {}: {source}", path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot parse {}: {source}", path.display())]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("cannot write {}: {source}", path.display())]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Config folder name used before the rename to SteamShelve.
const LEGACY_DIR: &str = "shelve";

/// Returns `<config dir>/steamshelve/config.toml`, the file settings are written to.
pub fn config_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("steamshelve").join("config.toml"))
}

/// Returns the file settings are read from: [`config_path`], or the legacy
/// `<config dir>/shelve/config.toml` while only that one exists.
fn read_path() -> Option<PathBuf> {
    let legacy = dirs::config_dir()?.join(LEGACY_DIR).join("config.toml");
    Some(pick_read_path(config_path()?, legacy))
}

fn pick_read_path(current: PathBuf, legacy: PathBuf) -> PathBuf {
    if !current.exists() && legacy.exists() {
        legacy
    } else {
        current
    }
}

/// Returns the SteamGridDB API key from [`API_KEY_ENV`], else from the config file.
pub fn api_key() -> Result<Option<String>, ConfigError> {
    if let Some(key) = std::env::var(API_KEY_ENV)
        .ok()
        .filter(|k| !k.trim().is_empty())
    {
        return Ok(Some(key.trim().to_owned()));
    }
    let path = read_path().ok_or(ConfigError::NoConfigDir)?;
    api_key_in(&path)
}

/// Stores `key` in the config file and returns the file path. Other settings in the file
/// are kept.
pub fn set_api_key(key: &str) -> Result<PathBuf, ConfigError> {
    let mut settings = load_settings()?;
    settings.api_key = Some(key.trim().to_owned());
    save_settings(&settings)
}

/// Loads the settings; a missing file gives the defaults. Ignores [`API_KEY_ENV`].
pub fn load_settings() -> Result<Settings, ConfigError> {
    load_settings_in(&read_path().ok_or(ConfigError::NoConfigDir)?)
}

/// Writes `settings`, keeping other keys in the file. Returns the file path.
pub fn save_settings(settings: &Settings) -> Result<PathBuf, ConfigError> {
    let path = config_path().ok_or(ConfigError::NoConfigDir)?;
    save_settings_in(&path, settings)?;
    Ok(path)
}

fn api_key_in(path: &Path) -> Result<Option<String>, ConfigError> {
    Ok(load_settings_in(path)?.api_key)
}

fn load_settings_in(path: &Path) -> Result<Settings, ConfigError> {
    let table = load(path)?;
    let string = |key: &str| {
        table
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Ok(Settings {
        api_key: string(API_KEY_FIELD),
        touch_layout: table
            .get(TOUCH_LAYOUT_FIELD)
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        appimage_install_dismissed: table
            .get(APPIMAGE_PROMPT_FIELD)
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        steam_dir: string(STEAM_DIR_FIELD).map(PathBuf::from),
        scan_folders: table
            .get(SCAN_FOLDERS_FIELD)
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default(),
        excluded_exes: table
            .get(EXCLUDED_EXES_FIELD)
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default(),
        presets: table
            .get(PRESETS_FIELD)
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let field = |key| item.get(key)?.as_str().map(str::to_owned);
                        let mut preset = Preset::new(&field("name")?, &field("text")?);
                        if let Some(kind) = field("kind").as_deref().and_then(PresetKind::parse) {
                            preset.kind = kind;
                        }
                        Some(preset)
                    })
                    .collect()
            }),
        sync: table
            .get(SYNC_FIELD)
            .and_then(|v| v.as_table())
            .map(load_sync)
            .unwrap_or_default(),
    })
}

fn load_sync(table: &toml::Table) -> SyncSettings {
    let string = |key: &str| {
        table
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    SyncSettings {
        device: string("device"),
        store: string("store").and_then(|s| StoreKind::parse(&s)),
        rclone: string("rclone").map(PathBuf::from),
        remote: string("remote"),
        folder: string("folder").map(PathBuf::from),
        cloud_folder: string("cloud_folder"),
        keep: table
            .get("keep")
            .and_then(|v| v.as_integer())
            .and_then(|n| usize::try_from(n).ok()),
        status_window: string("status_window").and_then(|s| StatusWindow::parse(&s)),
    }
}

/// Writes `sync` into `table`, keeping other keys in it.
fn save_sync(table: &mut toml::Table, sync: &SyncSettings) {
    let path = |p: &Option<PathBuf>| p.as_ref().map(|p| p.display().to_string().into());
    let fields: [(&str, Option<toml::Value>); 8] = [
        ("device", sync.device.clone().map(Into::into)),
        ("store", sync.store.map(|k| k.as_str().into())),
        ("rclone", path(&sync.rclone)),
        ("remote", sync.remote.clone().map(Into::into)),
        ("folder", path(&sync.folder)),
        ("cloud_folder", sync.cloud_folder.clone().map(Into::into)),
        (
            "keep",
            sync.keep
                .and_then(|n| i64::try_from(n).ok())
                .map(Into::into),
        ),
        (
            "status_window",
            sync.status_window.map(|w| w.as_str().into()),
        ),
    ];
    for (key, value) in fields {
        match value {
            Some(value) => table.insert(key.into(), value),
            None => table.remove(key),
        };
    }
}

fn save_settings_in(path: &Path, settings: &Settings) -> Result<(), ConfigError> {
    let mut table = load(path)?;
    let mut set = |key: &str, value: Option<toml::Value>| match value {
        Some(value) => {
            table.insert(key.into(), value);
        }
        None => {
            table.remove(key);
        }
    };
    set(
        TOUCH_LAYOUT_FIELD,
        settings.touch_layout.then_some(true.into()),
    );
    set(
        APPIMAGE_PROMPT_FIELD,
        settings.appimage_install_dismissed.then_some(true.into()),
    );
    set(
        API_KEY_FIELD,
        settings.api_key.as_deref().map(|k| k.trim().into()),
    );
    set(
        STEAM_DIR_FIELD,
        settings
            .steam_dir
            .as_ref()
            .map(|d| d.display().to_string().into()),
    );
    set(
        SCAN_FOLDERS_FIELD,
        Some(toml::Value::Array(
            settings
                .scan_folders
                .iter()
                .map(|f| f.display().to_string().into())
                .collect(),
        )),
    );
    set(
        EXCLUDED_EXES_FIELD,
        Some(toml::Value::Array(
            settings
                .excluded_exes
                .iter()
                .map(|p| p.display().to_string().into())
                .collect(),
        )),
    );
    set(
        PRESETS_FIELD,
        settings.presets.as_ref().map(|presets| {
            toml::Value::Array(
                presets
                    .iter()
                    .map(|p| {
                        let mut item = toml::Table::new();
                        item.insert("name".into(), p.name.clone().into());
                        item.insert("text".into(), p.text.clone().into());
                        item.insert("kind".into(), p.kind.as_str().into());
                        toml::Value::Table(item)
                    })
                    .collect(),
            )
        }),
    );
    let mut sync = table
        .get(SYNC_FIELD)
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_default();
    save_sync(&mut sync, &settings.sync);
    if sync.is_empty() {
        table.remove(SYNC_FIELD);
    } else {
        table.insert(SYNC_FIELD.into(), toml::Value::Table(sync));
    }
    let write_err = |source| ConfigError::Write {
        path: path.to_path_buf(),
        source,
    };
    // Write through a temp file and a rename, so a crash or another process (the GUI and
    // the `run` wrapper both read this file) never sees a partial file.
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(write_err)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(write_err)?;
    temp.write_all(table.to_string().as_bytes())
        .map_err(write_err)?;
    temp.persist(path).map_err(|e| write_err(e.error))?;
    Ok(())
}

fn load(path: &Path) -> Result<toml::Table, ConfigError> {
    match fs::read_to_string(path) {
        Ok(text) => text.parse().map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        }),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(toml::Table::new()),
        Err(source) => Err(ConfigError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_layout_defaults_to_off_and_keeps_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "other = 42\n").unwrap();
        let mut settings = load_settings_in(&path).unwrap();
        assert!(!settings.touch_layout);
        settings.touch_layout = true;
        save_settings_in(&path, &settings).unwrap();
        assert!(load_settings_in(&path).unwrap().touch_layout);
        settings.touch_layout = false;
        save_settings_in(&path, &settings).unwrap();
        assert!(!load_settings_in(&path).unwrap().touch_layout);
        assert_eq!(load(&path).unwrap()["other"].as_integer(), Some(42));
    }

    #[test]
    fn exclusions_match_paths_and_can_be_removed_after_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let exe = dir.path().join("game.exe");
        fs::write(&exe, "").unwrap();
        let alias = dir.path().join("./game.exe");
        let mut settings = Settings::default();
        settings.set_excluded(&exe, true);
        settings.set_excluded(&alias, true);
        assert_eq!(settings.excluded_exes.len(), 1);
        save_settings_in(&path, &settings).unwrap();
        let mut loaded = load_settings_in(&path).unwrap();
        assert!(loaded.is_excluded(&exe));
        fs::remove_file(&exe).unwrap();
        assert!(loaded.is_excluded(&exe));
        loaded.set_excluded(&exe, false);
        save_settings_in(&path, &loaded).unwrap();
        assert!(!load_settings_in(&path).unwrap().is_excluded(&alias));
    }

    #[test]
    fn including_a_game_removes_all_its_exclusions() {
        let exes = vec![
            PathBuf::from("/missing/main.exe"),
            PathBuf::from("/missing/alternate.exe"),
        ];
        let other = PathBuf::from("/missing/other.exe");
        let mut settings = Settings::default();
        settings.set_excluded(&exes[1], true);
        let exclusions = settings.exclusions();
        assert!(exclusions.contains_any(&exes));
        assert!(!exclusions.contains(&exes[0]));
        settings.set_excluded_exes(&exes, true);
        settings.set_excluded(&other, true);
        settings.set_excluded_exes(&exes, false);
        assert!(!settings.exclusions().contains_any(&exes));
        assert_eq!(settings.excluded_exes, vec![other]);
    }

    #[test]
    fn exclusions_use_platform_case_rules() {
        let mut settings = Settings::default();
        settings.set_excluded(Path::new("/missing/Game.exe"), true);
        assert_eq!(
            settings.is_excluded(Path::new("/missing/game.exe")),
            cfg!(windows)
        );
    }

    #[test]
    fn legacy_file_is_read_only_until_the_new_one_exists() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("steamshelve/config.toml");
        let legacy = dir.path().join("shelve/config.toml");
        assert_eq!(pick_read_path(current.clone(), legacy.clone()), current);

        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(&legacy, "").unwrap();
        assert_eq!(pick_read_path(current.clone(), legacy.clone()), legacy);

        fs::create_dir_all(current.parent().unwrap()).unwrap();
        fs::write(&current, "").unwrap();
        assert_eq!(pick_read_path(current.clone(), legacy), current);
    }

    #[test]
    fn appimage_prompt_choice_round_trips_and_defaults_to_false() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut settings = load_settings_in(&path).unwrap();
        assert!(!settings.appimage_install_dismissed);
        settings.appimage_install_dismissed = true;
        save_settings_in(&path, &settings).unwrap();
        assert!(load_settings_in(&path).unwrap().appimage_install_dismissed);
        settings.appimage_install_dismissed = false;
        save_settings_in(&path, &settings).unwrap();
        assert!(!load_settings_in(&path).unwrap().appimage_install_dismissed);
    }

    #[test]
    fn set_then_read_keeps_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("steamshelve/config.toml");
        assert_eq!(api_key_in(&path).unwrap(), None);

        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "other = 1\n").unwrap();
        let settings = Settings {
            api_key: Some(" abc123 \n".into()),
            appimage_install_dismissed: true,
            touch_layout: false,
            steam_dir: Some("/steam".into()),
            scan_folders: vec!["/games a".into(), "/games b".into()],
            excluded_exes: vec!["/games a/game.exe".into()],
            presets: None,
            sync: SyncSettings::default(),
        };
        save_settings_in(&path, &settings).unwrap();

        assert_eq!(api_key_in(&path).unwrap().as_deref(), Some("abc123"));
        let loaded = load_settings_in(&path).unwrap();
        assert_eq!(loaded.steam_dir, settings.steam_dir);
        assert_eq!(loaded.scan_folders, settings.scan_folders);
        assert_eq!(loaded.excluded_exes, settings.excluded_exes);
        assert!(fs::read_to_string(&path).unwrap().contains("other = 1"));

        save_settings_in(&path, &Settings::default()).unwrap();
        assert_eq!(load_settings_in(&path).unwrap(), Settings::default());
    }

    #[test]
    fn presets_are_stored_and_default_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let loaded = load_settings_in(&path).unwrap();
        assert_eq!(loaded.presets, None);
        assert_eq!(loaded.presets(), launch::default_presets());

        let presets = vec![
            Preset::new("Wayland", "PROTON_ENABLE_WAYLAND=1"),
            Preset::new("Gamescope", "gamescope -f --"),
        ];
        let settings = Settings {
            presets: Some(presets.clone()),
            ..Settings::default()
        };
        save_settings_in(&path, &settings).unwrap();
        assert_eq!(load_settings_in(&path).unwrap().presets, Some(presets));

        let empty = Settings {
            presets: Some(Vec::new()),
            ..Settings::default()
        };
        save_settings_in(&path, &empty).unwrap();
        assert_eq!(load_settings_in(&path).unwrap().presets(), Vec::new());
    }

    #[test]
    fn old_presets_infer_types_and_save_explicit_types() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            r#"
[[presets]]
name = "Resolution"
text = "-w 3440 -h 1440"
[[presets]]
name = "Wrapper"
text = "gamemoderun"
[[presets]]
name = "Environment"
text = "FOO=1"
[[presets]]
name = "Positional arguments"
text = "start game"
kind = "arguments"
"#,
        )
        .unwrap();
        let settings = load_settings_in(&path).unwrap();
        let kinds: Vec<_> = settings.presets().iter().map(|p| p.kind).collect();
        assert_eq!(
            kinds,
            [
                PresetKind::Arguments,
                PresetKind::Wrapper,
                PresetKind::Environment,
                PresetKind::Arguments
            ]
        );
        save_settings_in(&path, &settings).unwrap();
        assert_eq!(load_settings_in(&path).unwrap(), settings);
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("kind = \"arguments\"")
        );
    }

    #[test]
    fn sync_settings_round_trip_and_keep_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[sync]\nother = true\nkeep = -1\n").unwrap();
        assert_eq!(
            load_settings_in(&path).unwrap().sync,
            SyncSettings::default()
        );

        let sync = SyncSettings {
            device: Some("Desktop".into()),
            store: Some(StoreKind::Rclone),
            rclone: Some("/usr/bin/rclone".into()),
            remote: Some("gdrive".into()),
            folder: None,
            cloud_folder: Some("Saves".into()),
            keep: Some(5),
            status_window: Some(StatusWindow::Always),
        };
        let settings = Settings {
            sync: sync.clone(),
            ..Settings::default()
        };
        save_settings_in(&path, &settings).unwrap();
        assert_eq!(load_settings_in(&path).unwrap().sync, sync);
        assert!(fs::read_to_string(&path).unwrap().contains("other = true"));
    }
}
