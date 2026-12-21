//! Finds the Steam install, its users and its libraries, and detects a running Steam.

use std::fs;
use std::path::{Path, PathBuf};

use keyvalues_parser::{Obj, Value};

/// SteamID64 of account ID 0. Account ID = SteamID64 − this value.
const STEAM_ID64_BASE: u64 = 76_561_197_960_265_728;

const FLATPAK_ROOT_MARKER: &str = ".var/app/com.valvesoftware.Steam";

#[derive(Debug, thiserror::Error)]
pub enum SteamError {
    #[error("Steam install not found; searched: {}", list_paths(.searched))]
    NotFound { searched: Vec<PathBuf> },
    #[error("{} is not a Steam install (no `userdata` or `steamapps` folder)", .0.display())]
    NotSteamRoot(PathBuf),
    #[error("cannot read {}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot parse {}: {message}", path.display())]
    Vdf { path: PathBuf, message: String },
    #[error("no Steam users found under userdata/; log in to Steam once")]
    NoUsers,
    #[error("Steam user {0} not found under userdata/")]
    UnknownUser(u32),
    #[error("several Steam users found; choose one with --user: {}", list_users(.0))]
    AmbiguousUser(Vec<SteamUser>),
}

fn list_users(users: &[SteamUser]) -> String {
    let parts: Vec<_> = users
        .iter()
        .map(|u| match &u.persona_name {
            Some(name) => format!("{} ({name})", u.account_id),
            None => u.account_id.to_string(),
        })
        .collect();
    parts.join(", ")
}

/// Returns the user with ID `requested`, or the only user when `requested` is `None`.
/// Several users and no request is an error; the caller must ask.
pub fn select_user(users: &[SteamUser], requested: Option<u32>) -> Result<&SteamUser, SteamError> {
    match (requested, users) {
        (Some(id), _) => users
            .iter()
            .find(|u| u.account_id == id)
            .ok_or(SteamError::UnknownUser(id)),
        (None, []) => Err(SteamError::NoUsers),
        (None, [only]) => Ok(only),
        (None, _) => Err(SteamError::AmbiguousUser(users.to_vec())),
    }
}

fn list_paths(paths: &[PathBuf]) -> String {
    let parts: Vec<_> = paths.iter().map(|p| p.display().to_string()).collect();
    parts.join(", ")
}

/// A Steam install folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamRoot {
    pub path: PathBuf,
    /// True for the Flatpak build, which can only launch paths it has permission for.
    pub flatpak: bool,
}

/// A game Steam installed, from a library's `appmanifest_<appid>.acf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledGame {
    pub app_id: u32,
    pub name: String,
    /// `<library>/steamapps/common/<installdir>`.
    pub dir: PathBuf,
}

/// A Steam account with a folder under `userdata/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamUser {
    /// The `userdata/` folder name.
    pub account_id: u32,
    pub persona_name: Option<String>,
    pub most_recent: bool,
}

impl SteamRoot {
    /// Returns the Steam root at `dir`, or an error if it has no `userdata` or `steamapps`
    /// folder.
    pub fn at(dir: &Path) -> Result<Self, SteamError> {
        if !looks_like_root(dir) {
            return Err(SteamError::NotSteamRoot(dir.to_path_buf()));
        }
        Ok(Self::new(dir))
    }

    /// Returns `override_dir` if given, else the first Steam install found in the
    /// platform's usual locations.
    pub fn locate(override_dir: Option<&Path>) -> Result<Self, SteamError> {
        match override_dir {
            Some(dir) => Self::at(dir),
            None => Self::locate_in(&default_candidates()),
        }
    }

    /// Returns the first candidate that is a Steam root.
    pub fn locate_in(candidates: &[PathBuf]) -> Result<Self, SteamError> {
        candidates
            .iter()
            .find(|dir| looks_like_root(dir))
            .map(|dir| Self::new(dir))
            .ok_or_else(|| SteamError::NotFound {
                searched: candidates.to_vec(),
            })
    }

    fn new(dir: &Path) -> Self {
        let path = dunce::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let flatpak = path
            .to_string_lossy()
            .replace('\\', "/")
            .contains(FLATPAK_ROOT_MARKER);
        Self { path, flatpak }
    }

    /// Returns the users with a folder under `userdata/`, most recent first, then by
    /// account ID. Names come from `config/loginusers.vdf` when it exists.
    pub fn users(&self) -> Result<Vec<SteamUser>, SteamError> {
        let userdata = self.path.join("userdata");
        let entries = match fs::read_dir(&userdata) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => {
                return Err(SteamError::Io {
                    path: userdata,
                    source,
                });
            }
        };

        let login_users = self.login_users()?;
        let mut users: Vec<SteamUser> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
            .filter(|&id| id != 0)
            .map(|account_id| {
                let login = login_users.iter().find(|l| l.account_id == account_id);
                SteamUser {
                    account_id,
                    persona_name: login.and_then(|l| l.persona_name.clone()),
                    most_recent: login.is_some_and(|l| l.most_recent),
                }
            })
            .collect();
        users.sort_by_key(|u| (!u.most_recent, u.account_id));
        Ok(users)
    }

    fn login_users(&self) -> Result<Vec<SteamUser>, SteamError> {
        let path = self.path.join("config").join("loginusers.vdf");
        let Some(text) = read_optional(&path)? else {
            return Ok(Vec::new());
        };
        let root = parse_text_vdf(&path, &text)?;
        let Some(users) = root.get_obj() else {
            return Ok(Vec::new());
        };
        Ok(users
            .iter()
            .filter_map(|(steam_id, values)| {
                let account_id = steam_id
                    .parse::<u64>()
                    .ok()?
                    .checked_sub(STEAM_ID64_BASE)
                    .and_then(|id| u32::try_from(id).ok())?;
                let obj = values.first()?.get_obj()?;
                Some(SteamUser {
                    account_id,
                    persona_name: get_str_ci(obj, "PersonaName").map(str::to_owned),
                    most_recent: get_str_ci(obj, "MostRecent") == Some("1"),
                })
            })
            .collect())
    }

    /// Returns every Steam library folder, starting with the Steam root. Reads
    /// `steamapps/libraryfolders.vdf` in both its current format (`"0" { "path" "..." }`)
    /// and its pre-2021 format (`"1" "..."`).
    pub fn libraries(&self) -> Result<Vec<PathBuf>, SteamError> {
        let mut libraries = vec![self.path.clone()];
        let path = self.path.join("steamapps").join("libraryfolders.vdf");
        let Some(text) = read_optional(&path)? else {
            return Ok(libraries);
        };
        let root = parse_text_vdf(&path, &text)?;
        let Some(folders) = root.get_obj() else {
            return Ok(libraries);
        };
        for (key, values) in folders.iter() {
            if key.parse::<u32>().is_err() {
                continue;
            }
            let library = match values.first() {
                Some(Value::Str(s)) => Some(s.as_ref()),
                Some(Value::Obj(obj)) => get_str_ci(obj, "path"),
                None => None,
            };
            if let Some(library) = library {
                let library = dunce::canonicalize(library).unwrap_or_else(|_| library.into());
                if !libraries.contains(&library) {
                    libraries.push(library);
                }
            }
        }
        Ok(libraries)
    }
}

/// Returns the games installed in `libraries`, read from each library's
/// `steamapps/appmanifest_*.acf`. Skips manifests that cannot be read or parsed.
pub fn installed_games(libraries: &[PathBuf]) -> Vec<InstalledGame> {
    let mut games = Vec::new();
    for library in libraries {
        let steamapps = library.join("steamapps");
        let Ok(entries) = fs::read_dir(&steamapps) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            if !(file_name.starts_with("appmanifest_") && file_name.ends_with(".acf")) {
                continue;
            }
            let Ok(text) = fs::read_to_string(entry.path()) else {
                continue;
            };
            let Ok(Value::Obj(state)) = parse_text_vdf(&entry.path(), &text) else {
                continue;
            };
            let (Some(app_id), Some(installdir)) = (
                get_str_ci(&state, "appid").and_then(|id| id.parse().ok()),
                get_str_ci(&state, "installdir").filter(|d| !d.is_empty()),
            ) else {
                continue;
            };
            games.push(InstalledGame {
                app_id,
                name: get_str_ci(&state, "name").unwrap_or(installdir).to_owned(),
                dir: steamapps.join("common").join(installdir),
            });
        }
    }
    games
}

/// Returns true if `name` is a Steam tool installed like a game: Proton, the Steam Linux
/// Runtime, or the Steamworks redistributables.
pub fn is_steam_tool(name: &str) -> bool {
    name.starts_with("Proton ")
        || name.starts_with("Steam Linux Runtime")
        || name == "Steamworks Common Redistributables"
}

fn looks_like_root(dir: &Path) -> bool {
    dir.join("userdata").is_dir() || dir.join("steamapps").is_dir()
}

fn read_optional(path: &Path) -> Result<Option<String>, SteamError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(SteamError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn parse_text_vdf<'a>(path: &Path, text: &'a str) -> Result<Value<'a>, SteamError> {
    keyvalues_parser::parse(text)
        .map(|vdf| vdf.value)
        .map_err(|err| SteamError::Vdf {
            path: path.to_path_buf(),
            message: err.to_string(),
        })
}

/// Returns the first string value under `key`, matching the key case-insensitively.
/// Steam writes some keys in different case across versions (`MostRecent`, `mostrecent`).
fn get_str_ci<'a>(obj: &'a Obj<'_>, key: &str) -> Option<&'a str> {
    obj.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .and_then(|(_, values)| values.first())
        .and_then(Value::get_str)
}

#[cfg(unix)]
fn default_candidates() -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    vec![
        home.join(".steam/root"),
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
    ]
}

#[cfg(windows)]
fn default_candidates() -> Vec<PathBuf> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let mut candidates = Vec::new();
    if let Ok(path) = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Valve\Steam")
        .and_then(|key| key.get_value::<String, _>("SteamPath"))
    {
        candidates.push(PathBuf::from(path));
    }
    candidates.push(PathBuf::from(r"C:\Program Files (x86)\Steam"));
    candidates
}

/// Returns true if a Steam client process is running.
pub fn is_steam_running() -> bool {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    system
        .processes()
        .values()
        .any(|p| is_steam_process_name(&p.name().to_string_lossy()))
}

/// Starts the Steam client. Returns once the process is started. Steam runs in its own
/// process group, so it keeps running when SteamShelve or its terminal exits.
pub fn start(root: &SteamRoot) -> std::io::Result<()> {
    spawn_steam(root, &[])
}

/// Asks the running Steam client to exit by starting it with `-shutdown`. Returns once
/// the command is started; Steam exits a few seconds later.
pub fn request_shutdown(root: &SteamRoot) -> std::io::Result<()> {
    spawn_steam(root, &["-shutdown"])
}

fn spawn_steam(root: &SteamRoot, args: &[&str]) -> std::io::Result<()> {
    use std::process::{Command, Stdio};

    let mut command = if cfg!(windows) {
        Command::new(root.path.join("steam.exe"))
    } else if root.flatpak {
        let mut c = Command::new("flatpak");
        c.args(["run", "com.valvesoftware.Steam"]);
        c
    } else {
        Command::new(root.path.join("steam.sh"))
    };
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
}

fn is_steam_process_name(name: &str) -> bool {
    if cfg!(windows) {
        name.eq_ignore_ascii_case("steam.exe")
    } else {
        name == "steam"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn steam_dir() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("userdata")).unwrap();
        fs::create_dir_all(dir.path().join("steamapps")).unwrap();
        fs::create_dir_all(dir.path().join("config")).unwrap();
        dir
    }

    fn write(dir: &Path, rel: &str, text: &str) {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn locate_in_returns_first_candidate_with_steam_folders() {
        let empty = tempfile::tempdir().unwrap();
        let steam = steam_dir();
        let root = SteamRoot::locate_in(&[
            empty.path().to_path_buf(),
            empty.path().join("missing"),
            steam.path().to_path_buf(),
        ])
        .unwrap();
        assert_eq!(root.path, dunce::canonicalize(steam.path()).unwrap());
        assert!(!root.flatpak);
    }

    #[test]
    fn locate_in_lists_searched_paths_when_nothing_matches() {
        let empty = tempfile::tempdir().unwrap();
        let err = SteamRoot::locate_in(&[empty.path().to_path_buf()]).unwrap_err();
        assert!(matches!(err, SteamError::NotFound { searched } if searched.len() == 1));
    }

    #[test]
    fn at_rejects_a_folder_without_steam_folders() {
        let empty = tempfile::tempdir().unwrap();
        assert!(matches!(
            SteamRoot::at(empty.path()),
            Err(SteamError::NotSteamRoot(_))
        ));
    }

    #[test]
    fn flatpak_root_is_detected_from_its_path() {
        let home = tempfile::tempdir().unwrap();
        let dir = home
            .path()
            .join(".var/app/com.valvesoftware.Steam/.local/share/Steam");
        fs::create_dir_all(dir.join("userdata")).unwrap();
        assert!(SteamRoot::at(&dir).unwrap().flatpak);
    }

    #[test]
    fn users_skip_zero_and_non_numeric_folders_and_read_names() {
        let steam = steam_dir();
        for name in ["0", "111", "222", "anonymous"] {
            fs::create_dir_all(steam.path().join("userdata").join(name)).unwrap();
        }
        let id_222 = STEAM_ID64_BASE + 222;
        let id_111 = STEAM_ID64_BASE + 111;
        write(
            steam.path(),
            "config/loginusers.vdf",
            &format!(
                r#""users"
{{
    "{id_111}"
    {{
        "AccountName"   "first"
        "PersonaName"   "First"
        "MostRecent"    "0"
    }}
    "{id_222}"
    {{
        "AccountName"   "second"
        "PersonaName"   "Second"
        "mostrecent"    "1"
    }}
}}
"#
            ),
        );
        let users = SteamRoot::at(steam.path()).unwrap().users().unwrap();
        assert_eq!(
            users,
            vec![
                SteamUser {
                    account_id: 222,
                    persona_name: Some("Second".into()),
                    most_recent: true,
                },
                SteamUser {
                    account_id: 111,
                    persona_name: Some("First".into()),
                    most_recent: false,
                },
            ]
        );
    }

    #[test]
    fn users_without_loginusers_have_no_names() {
        let steam = steam_dir();
        fs::create_dir_all(steam.path().join("userdata/333")).unwrap();
        let users = SteamRoot::at(steam.path()).unwrap().users().unwrap();
        assert_eq!(users.len(), 1);
        assert_eq!(users[0].persona_name, None);
    }

    #[test]
    fn libraries_read_current_format_and_skip_non_library_keys() {
        let steam = steam_dir();
        let extra = tempfile::tempdir().unwrap();
        let extra_escaped = extra.path().to_string_lossy().replace('\\', r"\\");
        write(
            steam.path(),
            "steamapps/libraryfolders.vdf",
            &format!(
                r#""libraryfolders"
{{
    "0"
    {{
        "path"      "{root}"
        "apps"      {{ "440" "123" }}
    }}
    "1"
    {{
        "path"      "{extra_escaped}"
    }}
    "contentstatsid"    "123"
}}
"#,
                root = steam.path().to_string_lossy().replace('\\', r"\\"),
            ),
        );
        let libraries = SteamRoot::at(steam.path()).unwrap().libraries().unwrap();
        assert_eq!(
            libraries,
            vec![
                dunce::canonicalize(steam.path()).unwrap(),
                dunce::canonicalize(extra.path()).unwrap(),
            ]
        );
    }

    #[test]
    fn libraries_read_pre_2021_format() {
        let steam = steam_dir();
        write(
            steam.path(),
            "steamapps/libraryfolders.vdf",
            r#""LibraryFolders"
{
    "TimeNextStatsReport"   "123"
    "1"     "/mnt/games/SteamLibrary"
}
"#,
        );
        let libraries = SteamRoot::at(steam.path()).unwrap().libraries().unwrap();
        assert_eq!(libraries[1], PathBuf::from("/mnt/games/SteamLibrary"));
    }

    #[test]
    fn libraries_unescape_backslashes() {
        let steam = steam_dir();
        write(
            steam.path(),
            "steamapps/libraryfolders.vdf",
            r#""libraryfolders" { "1" { "path" "D:\\Games\\SteamLibrary" } }"#,
        );
        let libraries = SteamRoot::at(steam.path()).unwrap().libraries().unwrap();
        assert_eq!(libraries[1], PathBuf::from(r"D:\Games\SteamLibrary"));
    }

    #[test]
    fn libraries_without_file_return_only_root() {
        let steam = steam_dir();
        let libraries = SteamRoot::at(steam.path()).unwrap().libraries().unwrap();
        assert_eq!(libraries, vec![dunce::canonicalize(steam.path()).unwrap()]);
    }

    #[test]
    fn installed_games_read_app_manifests_and_skip_bad_ones() {
        let steam = steam_dir();
        write(
            steam.path(),
            "steamapps/appmanifest_440.acf",
            r#""AppState"
{
    "appid"     "440"
    "name"      "Team Fortress 2"
    "installdir"    "Team Fortress 2"
}
"#,
        );
        write(steam.path(), "steamapps/appmanifest_1.acf", "not vdf {");
        write(
            steam.path(),
            "steamapps/appmanifest_2.acf",
            r#""AppState" { "appid" "2" }"#,
        );
        let games = installed_games(&[steam.path().to_path_buf()]);
        assert_eq!(
            games,
            vec![InstalledGame {
                app_id: 440,
                name: "Team Fortress 2".into(),
                dir: steam.path().join("steamapps/common/Team Fortress 2"),
            }]
        );
    }

    #[test]
    fn steam_tools_are_recognised_by_name() {
        for tool in [
            "Proton 9.0",
            "Proton Experimental",
            "Steam Linux Runtime 3.0 (sniper)",
            "Steamworks Common Redistributables",
        ] {
            assert!(is_steam_tool(tool), "{tool}");
        }
        assert!(!is_steam_tool("Protonaut"));
        assert!(!is_steam_tool("Terraria"));
    }

    #[test]
    fn select_user_picks_requested_or_only_user() {
        let user = |account_id| SteamUser {
            account_id,
            persona_name: None,
            most_recent: false,
        };
        let one = [user(1)];
        let two = [user(1), user(2)];
        assert_eq!(select_user(&one, None).unwrap().account_id, 1);
        assert_eq!(select_user(&two, Some(2)).unwrap().account_id, 2);
        assert!(matches!(
            select_user(&two, None),
            Err(SteamError::AmbiguousUser(_))
        ));
        assert!(matches!(
            select_user(&two, Some(3)),
            Err(SteamError::UnknownUser(3))
        ));
        assert!(matches!(select_user(&[], None), Err(SteamError::NoUsers)));
    }

    #[test]
    fn steam_process_name_matches_platform_name_only() {
        if cfg!(windows) {
            assert!(is_steam_process_name("steam.exe"));
            assert!(is_steam_process_name("Steam.exe"));
        } else {
            assert!(is_steam_process_name("steam"));
            assert!(!is_steam_process_name("steamwebhelper"));
            assert!(!is_steam_process_name("Steam"));
        }
    }
}
