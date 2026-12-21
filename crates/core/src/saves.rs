//! Finds a game's save paths in the Ludusavi manifest
//! (<https://github.com/mtkennerly/ludusavi-manifest>, data from PCGamingWiki) and
//! resolves its placeholders to this device's folders.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

use crate::plan::normalize_name;

pub mod discovery;

pub const MANIFEST_URL: &str =
    "https://raw.githubusercontent.com/mtkennerly/ludusavi-manifest/master/data/manifest.yaml";

const MANIFEST_FILE: &str = "manifest.yaml";
const MANIFEST_INFO_FILE: &str = "manifest.json";
const MAX_MANIFEST_BYTES: u64 = 256 * 1024 * 1024;
/// Time between automatic manifest checks.
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, thiserror::Error)]
pub enum SavesError {
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot download the save list: {0}")]
    Download(String),
    #[error("cannot read the save list: {0}")]
    Parse(String),
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> SavesError + '_ {
    move |source| SavesError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// `manifest.json` next to the downloaded manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestInfo {
    pub etag: Option<String>,
    /// RFC 3339 time of the last check with the server.
    pub checked: Option<String>,
    /// RFC 3339 time the current file was downloaded.
    pub downloaded: Option<String>,
}

/// What [`update`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateOutcome {
    Downloaded,
    Unchanged,
    /// Checked less than a day ago; nothing was sent.
    Skipped,
}

/// Returns the manifest's path in `data_dir` (see [`crate::sync::data_dir`]).
pub fn manifest_path(data_dir: &Path) -> PathBuf {
    data_dir.join(MANIFEST_FILE)
}

/// Returns the stored download and check times; default when never downloaded.
pub fn manifest_info(data_dir: &Path) -> ManifestInfo {
    fs::read(data_dir.join(MANIFEST_INFO_FILE))
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default()
}

/// Downloads the manifest into `data_dir` when it changed on the server. Without `force`,
/// does nothing when the last check was less than a day ago. Sends the stored `ETag` so
/// an unchanged file is not sent again.
pub fn update(data_dir: &Path, force: bool) -> Result<UpdateOutcome, SavesError> {
    let mut info = manifest_info(data_dir);
    let path = manifest_path(data_dir);
    let now = jiff::Timestamp::now();
    let recent = info
        .checked
        .as_deref()
        .and_then(|t| t.parse::<jiff::Timestamp>().ok())
        .is_some_and(|t| now.duration_since(t).unsigned_abs() < CHECK_INTERVAL);
    if !force && recent && path.exists() {
        return Ok(UpdateOutcome::Skipped);
    }

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(120)))
        .user_agent(crate::user_agent())
        .http_status_as_error(false)
        .build()
        .into();
    let mut request = agent.get(MANIFEST_URL);
    if let Some(etag) = info.etag.as_deref().filter(|_| path.exists()) {
        request = request.header("If-None-Match", etag);
    }
    let mut response = request
        .call()
        .map_err(|e| SavesError::Download(e.to_string()))?;
    let outcome = match response.status().as_u16() {
        304 => UpdateOutcome::Unchanged,
        200 => {
            let etag = response
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let data = response
                .body_mut()
                .with_config()
                .limit(MAX_MANIFEST_BYTES)
                .read_to_vec()
                .map_err(|e| SavesError::Download(e.to_string()))?;
            let text = std::str::from_utf8(&data).map_err(|e| SavesError::Parse(e.to_string()))?;
            parse(text)?;
            write_atomic(&path, &data)?;
            info.etag = etag;
            info.downloaded = Some(now.to_string());
            UpdateOutcome::Downloaded
        }
        status => return Err(SavesError::Download(format!("HTTP {status}"))),
    };
    info.checked = Some(now.to_string());
    let data = serde_json::to_vec_pretty(&info).expect("manifest info serializes");
    write_atomic(&data_dir.join(MANIFEST_INFO_FILE), &data)?;
    Ok(outcome)
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<(), SavesError> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(io_err(dir))?;
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(io_err(dir))?;
    temp.write_all(data).map_err(io_err(path))?;
    temp.persist(path).map_err(|e| io_err(path)(e.error))?;
    Ok(())
}

/// Loads the downloaded manifest; `None` when it was never downloaded.
pub fn load(data_dir: &Path) -> Result<Option<Manifest>, SavesError> {
    let path = manifest_path(data_dir);
    match fs::read_to_string(&path) {
        Ok(text) => parse(&text).map(Some),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(SavesError::Io { path, source }),
    }
}

#[derive(Deserialize)]
struct RawGame {
    #[serde(default)]
    alias: Option<String>,
    #[serde(default, rename = "installDir")]
    install_dir: HashMap<String, IgnoredAny>,
    #[serde(default)]
    files: HashMap<String, RawFile>,
}

#[derive(Deserialize)]
struct RawFile {
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    when: Vec<RawWhen>,
}

#[derive(Deserialize)]
struct RawWhen {
    #[serde(default)]
    os: Option<String>,
}

/// A manifest game with save files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Game {
    pub title: String,
    /// Folder names the game installs into.
    pub install_dirs: Vec<String>,
    /// Save paths with placeholders, sorted.
    pub saves: Vec<SaveEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveEntry {
    pub path: String,
    /// Operating systems the path applies to (`windows`, `linux`, `mac`); empty for all.
    pub os: Vec<String>,
}

/// The save list: games with save files, found by name.
#[derive(Debug, Default)]
pub struct Manifest {
    games: HashMap<String, Game>,
    /// [`normalize_name`] of every title and alias, to the title.
    names: HashMap<String, String>,
}

/// Parses manifest YAML. Keeps only games with `save` files and aliases of them.
pub fn parse(text: &str) -> Result<Manifest, SavesError> {
    let options = serde_saphyr::options! {
        budget: serde_saphyr::budget! {
            max_events: usize::MAX,
            max_nodes: usize::MAX,
            max_total_scalar_bytes: usize::MAX,
        },
    };
    let raw: HashMap<String, RawGame> = serde_saphyr::from_str_with_options(text, options)
        .map_err(|e| SavesError::Parse(e.to_string()))?;
    let mut manifest = Manifest::default();
    let mut aliases = Vec::new();
    for (title, game) in raw {
        if let Some(target) = game.alias {
            aliases.push((title, target));
            continue;
        }
        let mut saves: Vec<SaveEntry> = game
            .files
            .into_iter()
            .filter(|(_, file)| file.tags.iter().any(|t| t == "save"))
            .map(|(path, file)| {
                let mut os: Vec<String> = file.when.into_iter().filter_map(|w| w.os).collect();
                if file_applies_everywhere(&os) {
                    os.clear();
                }
                os.sort();
                os.dedup();
                SaveEntry { path, os }
            })
            .collect();
        if saves.is_empty() {
            continue;
        }
        saves.sort_by(|a, b| a.path.cmp(&b.path));
        let mut install_dirs: Vec<String> = game.install_dir.into_keys().collect();
        install_dirs.sort();
        manifest
            .names
            .entry(normalize_name(&title))
            .or_insert_with(|| title.clone());
        manifest.games.insert(
            title.clone(),
            Game {
                title,
                install_dirs,
                saves,
            },
        );
    }
    for (alias, target) in aliases {
        if manifest.games.contains_key(&target) {
            manifest
                .names
                .entry(normalize_name(&alias))
                .or_insert(target);
        }
    }
    Ok(manifest)
}

/// A `when` list with a condition that names no OS applies to every OS.
fn file_applies_everywhere(os: &[String]) -> bool {
    os.is_empty()
}

impl Manifest {
    /// Returns up to 20 titles matching a title or alias fragment, with exact matches first.
    pub fn search(&self, query: &str) -> Vec<&Game> {
        let key = normalize_name(query);
        if key.is_empty() {
            return Vec::new();
        }
        let mut titles: Vec<_> = self
            .names
            .iter()
            .filter(|(name, _)| name.contains(&key))
            .map(|(name, title)| (name != &key, title))
            .collect();
        titles.sort();
        let mut seen = std::collections::HashSet::new();
        titles
            .into_iter()
            .filter(|(_, title)| seen.insert(*title))
            .filter_map(|(_, title)| self.games.get(title))
            .take(20)
            .collect()
    }

    /// Returns the game whose title or alias matches `name` after [`normalize_name`].
    pub fn find(&self, name: &str) -> Option<&Game> {
        let key = normalize_name(name);
        if key.is_empty() {
            return None;
        }
        self.games.get(self.names.get(&key)?)
    }

    pub fn len(&self) -> usize {
        self.games.len()
    }

    pub fn is_empty(&self) -> bool {
        self.games.is_empty()
    }
}

/// The platform a shortcut's game runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Linux,
    /// A Windows game run by Proton on Linux.
    Proton,
}

impl Platform {
    /// Returns the platform for a shortcut's executable on this OS: Proton for `.exe`,
    /// `.bat` and `.msi` files on Linux.
    pub fn for_exe(exe: &Path) -> Self {
        if cfg!(windows) {
            return Self::Windows;
        }
        let windows_file = exe
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| ["exe", "bat", "msi"].contains(&e.to_ascii_lowercase().as_str()));
        if windows_file {
            Self::Proton
        } else {
            Self::Linux
        }
    }

    fn manifest_os(self) -> &'static str {
        match self {
            Self::Windows | Self::Proton => "windows",
            Self::Linux => "linux",
        }
    }
}

/// The folders placeholders resolve to on one device for one game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folders {
    pub platform: Platform,
    /// `<base>`: the game's install folder.
    pub base: PathBuf,
    pub home: PathBuf,
    pub win_app_data: Option<PathBuf>,
    pub win_local_app_data: Option<PathBuf>,
    pub win_documents: Option<PathBuf>,
    pub win_program_data: Option<PathBuf>,
    pub win_public: Option<PathBuf>,
    pub win_dir: Option<PathBuf>,
    /// The folder `C:/` stands for in absolute Windows paths.
    pub drive_c: Option<PathBuf>,
    pub xdg_data: Option<PathBuf>,
    pub xdg_config: Option<PathBuf>,
    pub os_user_name: Option<String>,
}

/// Returns the Proton prefix Steam uses for shortcut `app_id`:
/// `<steam root>/steamapps/compatdata/<app_id>/pfx`. Steam creates it on the first launch.
pub fn proton_prefix(steam_root: &Path, app_id: u32) -> PathBuf {
    steam_root
        .join("steamapps")
        .join("compatdata")
        .join(app_id.to_string())
        .join("pfx")
}

impl Folders {
    /// Returns this device's folders for a game installed in `base`. A Proton game uses
    /// the user folders inside `prefix`.
    pub fn new(platform: Platform, base: PathBuf, prefix: Option<&Path>) -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        match (platform, prefix) {
            (Platform::Proton, Some(prefix)) => {
                let drive_c = prefix.join("drive_c");
                let user = drive_c.join("users").join("steamuser");
                Self {
                    platform,
                    base,
                    win_app_data: Some(user.join("AppData").join("Roaming")),
                    win_local_app_data: Some(user.join("AppData").join("Local")),
                    win_documents: Some(user.join("Documents")),
                    win_program_data: Some(drive_c.join("ProgramData")),
                    win_public: Some(drive_c.join("users").join("Public")),
                    win_dir: Some(drive_c.join("windows")),
                    home: user,
                    drive_c: Some(drive_c),
                    xdg_data: None,
                    xdg_config: None,
                    os_user_name: Some("steamuser".to_owned()),
                }
            }
            (Platform::Windows, _) => {
                let env = |name| std::env::var_os(name).map(PathBuf::from);
                Self {
                    platform,
                    base,
                    win_app_data: dirs::data_dir(),
                    win_local_app_data: dirs::data_local_dir(),
                    win_documents: dirs::document_dir(),
                    win_program_data: env("PROGRAMDATA"),
                    win_public: env("PUBLIC"),
                    win_dir: env("WINDIR"),
                    drive_c: env("SystemDrive")
                        .map(|d| PathBuf::from(format!("{}\\", d.display()))),
                    home,
                    xdg_data: None,
                    xdg_config: None,
                    os_user_name: std::env::var("USERNAME").ok(),
                }
            }
            _ => Self {
                platform,
                base,
                win_app_data: None,
                win_local_app_data: None,
                win_documents: None,
                win_program_data: None,
                win_public: None,
                win_dir: None,
                drive_c: None,
                xdg_data: dirs::data_dir(),
                xdg_config: dirs::config_dir(),
                os_user_name: std::env::var("USER").ok(),
                home,
            },
        }
    }

    /// Placeholders with their folders, longest folder first, for [`Folders::unresolve`].
    fn placeholders(&self) -> Vec<(&'static str, &Path)> {
        let mut list: Vec<(&'static str, &Path)> = [
            ("<base>", Some(self.base.as_path())),
            ("<winAppData>", self.win_app_data.as_deref()),
            ("<winLocalAppData>", self.win_local_app_data.as_deref()),
            ("<winDocuments>", self.win_documents.as_deref()),
            ("<winProgramData>", self.win_program_data.as_deref()),
            ("<winPublic>", self.win_public.as_deref()),
            ("<winDir>", self.win_dir.as_deref()),
            ("<xdgData>", self.xdg_data.as_deref()),
            ("<xdgConfig>", self.xdg_config.as_deref()),
            ("<home>", Some(self.home.as_path())),
        ]
        .into_iter()
        .filter_map(|(name, path)| Some((name, path?)))
        .filter(|(_, path)| !path.as_os_str().is_empty())
        .collect();
        list.sort_by_key(|(_, path)| std::cmp::Reverse(path.as_os_str().len()));
        list
    }

    /// Returns `path` with its placeholders replaced, or `None` when a placeholder has no
    /// folder here. `<storeUserId>` becomes `*`.
    pub fn resolve(&self, path: &str) -> Option<PathBuf> {
        let mut text = path.replace("<storeUserId>", "*");
        const USER_FOLDER: &str = "C:/Users/<osUserName>";
        if text
            .get(..USER_FOLDER.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(USER_FOLDER))
        {
            text = format!("<home>{}", &text[USER_FOLDER.len()..]);
        }
        if let Some(name) = &self.os_user_name {
            text = text.replace("<osUserName>", name);
        }
        let (folder, rest): (PathBuf, &str) = if let Some(rest) = text.strip_prefix("C:") {
            (self.drive_c.clone()?, rest)
        } else if text.starts_with('<') {
            let end = text.find('>')?;
            let name = &text[..=end];
            let folder = self
                .placeholders()
                .into_iter()
                .find(|(n, _)| *n == name)?
                .1
                .to_path_buf();
            (folder, &text[end + 1..])
        } else {
            return None;
        };
        if rest.contains('<') {
            return None;
        }
        // Text right after a placeholder extends its last folder name:
        // `<winLocalAppData>Low` is `AppData/LocalLow`.
        let mut parts = rest.split('/');
        let mut folder = folder;
        if let Some(first) = parts.next().filter(|p| !p.is_empty()) {
            let name = folder.file_name()?.to_string_lossy().into_owned();
            folder.set_file_name(format!("{name}{first}"));
        }
        Some(
            parts
                .filter(|p| !p.is_empty())
                .fold(folder, |acc, part| acc.join(part)),
        )
    }

    /// Returns `path` with the longest known folder it is inside replaced by its
    /// placeholder, using `/`. Paths outside every known folder are returned as they are.
    pub fn unresolve(&self, path: &Path) -> String {
        for (name, folder) in self.placeholders() {
            if let Some(rest) = strip_folder(path, folder) {
                let rest: Vec<String> = rest
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                return if rest.is_empty() {
                    name.to_owned()
                } else {
                    format!("{name}/{}", rest.join("/"))
                };
            }
        }
        path.display().to_string()
    }
}

/// Returns `path` below `folder`, comparing case-insensitively on Windows.
fn strip_folder<'a>(path: &'a Path, folder: &Path) -> Option<&'a Path> {
    if cfg!(windows) {
        let lower = |p: &Path| p.to_string_lossy().to_lowercase().replace('/', "\\");
        let (p, f) = (lower(path), lower(folder));
        let f = f.trim_end_matches('\\');
        let rest = p.strip_prefix(f)?;
        if !rest.is_empty() && !rest.starts_with('\\') {
            return None;
        }
        let skip = path.to_string_lossy().len() - rest.len();
        let rest = &path.to_str()?[skip..];
        Some(Path::new(rest.trim_start_matches(['\\', '/'])))
    } else {
        path.strip_prefix(folder).ok()
    }
}

/// Returns the folder `<base>` stands for: the nearest ancestor of `exe` named like one
/// of the game's install folders (compared with [`normalize_name`]), else the nearest of
/// `start_dir` and its parents with a name that is not generic, such as `steam` or `bin`.
pub fn base_dir(game: &Game, exe: &Path, start_dir: &Path) -> PathBuf {
    let names: Vec<String> = game
        .install_dirs
        .iter()
        .map(|d| normalize_name(d))
        .collect();
    exe.ancestors()
        .skip(1)
        .find(|dir| {
            dir.file_name()
                .is_some_and(|n| names.contains(&normalize_name(&n.to_string_lossy())))
        })
        .map(Path::to_path_buf)
        .unwrap_or_else(|| discovery::game_root(start_dir))
}

/// Returns the save paths of `game` that apply to `platform`, with placeholders. Leaves
/// out paths under a store's folder (`<root>`) and paths that are a whole known folder,
/// such as `<base>` or `<home>`.
pub fn save_paths(game: &Game, platform: Platform) -> Vec<String> {
    game.saves
        .iter()
        .filter(|s| s.os.is_empty() || s.os.iter().any(|o| o == platform.manifest_os()))
        .map(|s| s.path.clone())
        .filter(|p| !p.contains("<root>") && !p.contains("<game>"))
        .filter(|p| {
            let rest = match p.find('>') {
                Some(end) if p.starts_with('<') => &p[end + 1..],
                _ => p.strip_prefix("C:").unwrap_or(p),
            };
            !rest.trim_matches('/').is_empty()
        })
        .collect()
}

/// Program names of launchers that sync saves themselves.
const LAUNCHERS: [&str; 6] = [
    "heroic",
    "lutris",
    "legendary",
    "gogdl",
    "bottles",
    "playnite",
];

/// Returns true when a shortcut starts a launcher with its own cloud saves: its
/// executable's file name or its launch options use its URL scheme, such as `heroic://` or `lutris:`.
pub fn is_launcher(exe: &str, launch_options: &str) -> bool {
    let file = exe.rsplit(['/', '\\']).next().unwrap_or(exe).to_lowercase();
    let options = launch_options.to_lowercase();
    LAUNCHERS
        .iter()
        .any(|l| file.contains(l) || options.contains(&format!("{l}:")))
}

/// A shortcut's save paths on this device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutSaves {
    /// The manifest title; `None` for a folder the user picked.
    pub title: Option<String>,
    /// Save paths with placeholders, for the cloud game.
    pub cloud_paths: Vec<String>,
    /// The same paths resolved here, in the same order.
    pub local_paths: Vec<PathBuf>,
}

/// Returns the folders for shortcut `app_id` with executable `exe`, installed in `base`.
/// A Proton game's prefix is under `steam_root`.
pub fn shortcut_folders(exe: &Path, base: PathBuf, app_id: u32, steam_root: &Path) -> Folders {
    let platform = Platform::for_exe(exe);
    let prefix = proton_prefix(steam_root, app_id);
    Folders::new(platform, base, Some(&prefix))
}

/// Returns the save paths the manifest lists for a shortcut, resolved here. `None` when
/// no manifest game matches `name` or none of its paths applies to this platform.
pub fn find_for_shortcut(
    manifest: &Manifest,
    name: &str,
    exe: &Path,
    start_dir: &Path,
    app_id: u32,
    steam_root: &Path,
) -> Option<ShortcutSaves> {
    let game = manifest.find(name)?;
    let folders = shortcut_folders(exe, base_dir(game, exe, start_dir), app_id, steam_root);
    let (cloud_paths, local_paths): (Vec<String>, Vec<PathBuf>) =
        save_paths(game, folders.platform)
            .into_iter()
            .filter_map(|p| {
                let local = folders.resolve(&p)?;
                Some((p, local))
            })
            .unzip();
    (!cloud_paths.is_empty()).then(|| ShortcutSaves {
        title: Some(game.title.clone()),
        cloud_paths,
        local_paths,
    })
}

/// Returns `paths` resolved here, or `None` when one of them has a placeholder with no
/// folder on this device.
pub fn resolve_all(folders: &Folders, paths: &[String]) -> Option<Vec<PathBuf>> {
    paths.iter().map(|p| folders.resolve(p)).collect()
}

/// Resolves portable cloud paths. Absolute paths require a local choice on each device.
pub fn resolve_cloud_paths(folders: &Folders, paths: &[String]) -> Option<Vec<PathBuf>> {
    if paths.is_empty() || paths.iter().any(|p| !p.starts_with('<')) {
        return None;
    }
    resolve_all(folders, paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"
---
"Hollow Knight":
  files:
    "<winLocalAppData>Low/Team Cherry/Hollow Knight":
      tags:
        - save
      when:
        - os: windows
    "<xdgConfig>/unity3d/Team Cherry/Hollow Knight":
      tags:
        - save
      when:
        - os: linux
    "<base>/hollow_knight_Data/output_log.txt":
      tags:
        - config
  installDir:
    Hollow Knight: {}
  steam:
    id: 367520
"HK":
  alias: Hollow Knight
"Celeste":
  files:
    "<base>/Saves":
      tags:
        - save
    "<root>/userdata/<storeUserId>/504230/remote":
      tags:
        - save
      when:
        - store: steam
    "<base>":
      tags:
        - save
"No Saves":
  steam:
    id: 1
"#;

    #[test]
    fn parse_keeps_games_with_saves_and_their_aliases() {
        let manifest = parse(MANIFEST).unwrap();
        assert_eq!(manifest.len(), 2);
        let hk = manifest.find("hollow-knight").unwrap();
        assert_eq!(hk.title, "Hollow Knight");
        assert_eq!(hk.install_dirs, ["Hollow Knight"]);
        assert_eq!(hk.saves.len(), 2);
        assert_eq!(manifest.find("HK").unwrap().title, "Hollow Knight");
        assert!(manifest.find("No Saves").is_none());
        assert!(manifest.find("").is_none());
    }

    #[test]
    fn title_search_matches_fragments_and_aliases_without_duplicates() {
        let manifest = parse(MANIFEST).unwrap();
        assert_eq!(
            manifest
                .search("knight")
                .iter()
                .map(|g| g.title.as_str())
                .collect::<Vec<_>>(),
            ["Hollow Knight"]
        );
        assert_eq!(manifest.search("HK")[0].title, "Hollow Knight");
        assert!(manifest.search(" ").is_empty());
        assert!(manifest.search("unknown").is_empty());
    }

    #[test]
    fn cloud_paths_resolve_to_this_devices_prefix() {
        let folders = Folders::new(
            Platform::Proton,
            PathBuf::from("game"),
            Some(Path::new("prefix")),
        );
        let paths = vec!["<winLocalAppData>/Studio/Game".to_owned()];
        assert_eq!(
            resolve_cloud_paths(&folders, &paths),
            Some(vec![PathBuf::from(
                "prefix/drive_c/users/steamuser/AppData/Local/Studio/Game"
            )])
        );
        assert!(resolve_cloud_paths(&folders, &["/another/device/save".into()]).is_none());
        assert!(resolve_cloud_paths(&folders, &["<xdgConfig>/Game".into()]).is_none());
        assert!(resolve_cloud_paths(&folders, &[]).is_none());
    }

    #[test]
    fn save_paths_follow_the_platform() {
        let manifest = parse(MANIFEST).unwrap();
        let hk = manifest.find("Hollow Knight").unwrap();
        assert_eq!(
            save_paths(hk, Platform::Proton),
            ["<winLocalAppData>Low/Team Cherry/Hollow Knight"]
        );
        assert_eq!(
            save_paths(hk, Platform::Linux),
            ["<xdgConfig>/unity3d/Team Cherry/Hollow Knight"]
        );
        let celeste = manifest.find("Celeste").unwrap();
        assert_eq!(save_paths(celeste, Platform::Linux), ["<base>/Saves"]);
    }

    #[test]
    fn base_is_the_install_folder_or_the_start_dir() {
        let manifest = parse(MANIFEST).unwrap();
        let hk = manifest.find("Hollow Knight").unwrap();
        let exe = Path::new("/games/hollow knight/bin/hollow_knight.exe");
        assert_eq!(
            base_dir(hk, exe, Path::new("/start")),
            Path::new("/games/hollow knight")
        );
        let other = Path::new("/games/hk/hollow_knight.exe");
        assert_eq!(
            base_dir(hk, other, Path::new("/start")),
            Path::new("/start")
        );
        assert_eq!(
            base_dir(hk, other, Path::new("/games/Hidden Game/platform/steam")),
            Path::new("/games/Hidden Game")
        );
    }

    #[cfg(unix)]
    #[test]
    fn proton_paths_resolve_inside_the_prefix_and_back() {
        let prefix = Path::new("/steam/steamapps/compatdata/123/pfx");
        let folders = Folders::new(Platform::Proton, "/games/Celeste".into(), Some(prefix));
        let user = prefix.join("drive_c/users/steamuser");
        assert_eq!(
            folders.resolve("<winLocalAppData>Low/Team Cherry/Hollow Knight"),
            Some(user.join("AppData/LocalLow/Team Cherry/Hollow Knight"))
        );
        assert_eq!(
            folders.resolve("<winLocalAppData>/Team Cherry/Hollow Knight"),
            Some(user.join("AppData/Local/Team Cherry/Hollow Knight"))
        );
        assert_eq!(
            folders.resolve("<winDocuments>/My Games/<storeUserId>"),
            Some(user.join("Documents/My Games/*"))
        );
        assert_eq!(
            folders.resolve("C:/Users/<osUserName>/Saved Games/X"),
            Some(user.join("Saved Games/X"))
        );
        assert_eq!(
            folders.resolve("<base>/Saves"),
            Some(PathBuf::from("/games/Celeste/Saves"))
        );
        assert_eq!(folders.resolve("<xdgData>/x"), None);

        assert_eq!(
            folders.unresolve(&user.join("AppData/Roaming/Studio/Game")),
            "<winAppData>/Studio/Game"
        );
        assert_eq!(
            folders.unresolve(&user.join("Saved Games")),
            "<home>/Saved Games"
        );
        assert_eq!(
            folders.unresolve(Path::new("/games/Celeste/Saves")),
            "<base>/Saves"
        );
        assert_eq!(folders.unresolve(Path::new("/elsewhere/x")), "/elsewhere/x");
    }

    #[test]
    fn launchers_are_found_by_program_or_url() {
        assert!(is_launcher("/usr/bin/heroic", ""));
        assert!(is_launcher(
            "flatpak",
            "run net.lutris.Lutris lutris:rungame/x"
        ));
        assert!(is_launcher(
            "/usr/bin/xdg-open",
            "heroic://launch?appName=Sugar"
        ));
        assert!(!is_launcher("/games/Celeste/Celeste", ""));
    }

    /// Parses the downloaded manifest in `STEAMSHELVE_MANIFEST` and prints the time taken.
    #[test]
    #[ignore]
    fn real_manifest_parses() {
        let path = std::env::var("STEAMSHELVE_MANIFEST").expect("STEAMSHELVE_MANIFEST");
        let text = fs::read_to_string(path).unwrap();
        let start = std::time::Instant::now();
        let manifest = parse(&text).unwrap();
        println!("{} games in {:?}", manifest.len(), start.elapsed());
        assert!(manifest.len() > 10_000);
        assert!(manifest.find("Celeste").is_some());
    }

    /// Prints the save files found for every shortcut in `STEAMSHELVE_SHORTCUTS` (default
    /// `fixtures-private/shortcuts.vdf`),
    /// using the manifest in `STEAMSHELVE_MANIFEST` and the Proton prefixes under
    /// `STEAMSHELVE_STEAM_ROOT`. Reads only.
    #[test]
    #[ignore]
    fn private_shortcuts_saves() {
        let manifest_path = std::env::var("STEAMSHELVE_MANIFEST").expect("STEAMSHELVE_MANIFEST");
        let steam_root = PathBuf::from(std::env::var("STEAMSHELVE_STEAM_ROOT").expect("root"));
        let manifest = parse(&fs::read_to_string(manifest_path).unwrap()).unwrap();
        let fixture = std::env::var_os("STEAMSHELVE_SHORTCUTS")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures-private/shortcuts.vdf")
            });
        let file = crate::shortcuts::ShortcutsFile::load(&fixture).unwrap();
        for s in file.shortcuts() {
            let exe = Path::new(crate::shortcuts::unquote(s.exe));
            let start = Path::new(crate::shortcuts::unquote(s.start_dir));
            match find_for_shortcut(&manifest, s.name, exe, start, s.app_id, &steam_root) {
                None => println!("{}: no match", s.name),
                Some(found) => {
                    println!("{} -> {:?}", s.name, found.title);
                    for (cloud, local) in found.cloud_paths.iter().zip(&found.local_paths) {
                        println!("  {cloud}\n    {}", local.display());
                    }
                    for file in crate::sync::save_files(&found.local_paths).unwrap() {
                        println!("    file {}", file.display());
                    }
                }
            }
        }
    }
}
