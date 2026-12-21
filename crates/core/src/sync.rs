//! Syncs the save folders of chosen games with a cloud folder ([`crate::cloud`]).
//!
//! Cloud layout: `games/<sync-id>/game.json` ([`GameInfo`]), `games/<sync-id>/state.json`
//! ([`CloudState`]), `games/<sync-id>/revs/<revision>.zip` and, while a device plays the
//! game and until its saves are uploaded, `games/<sync-id>/session.json` ([`Session`]). Local files under
//! [`data_dir`]: `sync/<sync-id>.json` ([`LocalGame`]) and
//! `save-backups/<sync-id>/<YYYYmmdd-HHMMSS-mmm>.zip`.
//!
//! Zip entries and file keys are `<save path index>/<path below the save path's folder>`,
//! with `/`: `<dir>/Saves` stores `0/Saves/slot1.sav`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cloud::{self, CloudError, SetupError, Store};
use crate::config::SyncSettings;
use crate::shortcuts::split_stamp;

/// Number of cloud revisions and local backups kept per game when no number is set.
pub const DEFAULT_KEEP: usize = 10;

/// Number of games checked or synced at the same time.
pub const PARALLEL_GAMES: usize = 4;

/// Calls `f` for every item of `items` on up to [`PARALLEL_GAMES`] threads and returns the
/// results in the order of `items`.
pub fn parallel_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut results: Vec<(usize, R)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..PARALLEL_GAMES.min(items.len()))
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(item) = items.get(i) else {
                            return done;
                        };
                        done.push((i, f(item)));
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().expect("parallel_map worker panicked"))
            .collect()
    });
    results.sort_by_key(|(i, _)| *i);
    results.into_iter().map(|(_, r)| r).collect()
}

/// Returns `<data dir>/steamshelve`, the folder for local sync state and save backups.
pub fn data_dir() -> Option<PathBuf> {
    Some(dirs::data_dir()?.join("steamshelve"))
}

/// Returns the default device name: this computer's name, and on Linux the first 4
/// characters of `/etc/machine-id`. Every Steam Deck is named `steamdeck`.
pub fn default_device_name() -> String {
    let host = sysinfo::System::host_name().unwrap_or_else(|| "this device".to_owned());
    match machine_suffix() {
        Some(suffix) => format!("{host}-{suffix}"),
        None => host,
    }
}

#[cfg(target_os = "linux")]
fn machine_suffix() -> Option<String> {
    let id = fs::read_to_string("/etc/machine-id").ok()?;
    let id = id.trim();
    (id.len() >= 4 && id.is_ascii()).then(|| id[..4].to_owned())
}

#[cfg(not(target_os = "linux"))]
fn machine_suffix() -> Option<String> {
    None
}

/// A cloud game's `game.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameInfo {
    pub name: String,
    /// Save paths with placeholders; each device resolves them to its own paths.
    pub save_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileInfo {
    /// SHA-256 of the contents, lowercase hex.
    pub hash: String,
    pub size: u64,
}

/// Save files by key (`<save path index>/<relative path>`).
pub type Files = BTreeMap<String, FileInfo>;

/// One upload in a cloud game's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionInfo {
    pub revision: u64,
    pub device: String,
    /// RFC 3339 time of the upload.
    pub time: String,
}

/// A cloud game's `state.json`: the current revision and the revisions kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudState {
    pub revision: u64,
    pub files: Files,
    pub device: String,
    pub time: String,
    /// Kept revisions, newest first; includes the current one.
    #[serde(default)]
    pub history: Vec<RevisionInfo>,
}

/// A cloud game's `session.json`: a device started the game and its saves are not
/// uploaded yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub device: String,
    pub time: String,
}

/// The revision this device last synced and its files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Synced {
    pub revision: u64,
    pub files: Files,
}

/// A game synced on this device: `sync/<sync-id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalGame {
    pub sync_id: String,
    pub name: String,
    /// This device's save paths (folders, files or globs), in the order of
    /// [`GameInfo::save_paths`].
    pub save_paths: Vec<PathBuf>,
    /// `None` until the first sync on this device.
    pub synced: Option<Synced>,
    /// App ID of the shortcut sync was turned on for, so the app finds the game when the
    /// launch options lack the wrapper.
    #[serde(default)]
    pub app_id: Option<u32>,
    /// Whether this device wrote the cloud `session.json` and has not removed it yet.
    #[serde(default)]
    pub session_open: bool,
}

/// What a sync of one game does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// No save files here and no cloud revision.
    NoSaves,
    /// Local and cloud saves are the same.
    Synced,
    /// Only the local saves changed.
    Upload,
    /// Only the cloud saves changed, or the local saves are empty.
    Download,
    /// Both changed, or this device has saves that differ from the cloud on its first sync.
    Conflict,
}

/// The result of [`Syncer::check`].
#[derive(Debug, Clone)]
pub struct Check {
    pub action: Action,
    pub local: Files,
    pub cloud: Option<CloudState>,
}

/// What a sync did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    NoSaves,
    Synced,
    Uploaded(u64),
    Downloaded(u64),
    /// Nothing was changed; resolve with [`Syncer::resolve`].
    Conflict,
}

/// The copy a conflict keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Local,
    Cloud,
}

/// A zip of local saves made before they were replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backup {
    pub path: PathBuf,
    /// Why it was made, such as `before revision 3`.
    pub reason: String,
}

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error(transparent)]
    Cloud(#[from] CloudError),
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot read {path}: {message}")]
    Format { path: String, message: String },
    #[error("invalid sync ID {0:?}: use lowercase letters, digits and -")]
    BadId(String),
    #[error("{0} is not synced on this device")]
    NotSynced(String),
    #[error("{0} is synced on this device already")]
    AlreadySynced(String),
    #[error("cloud game {id} has {cloud} save paths; {local} given")]
    PathCount {
        id: String,
        cloud: usize,
        local: usize,
    },
    #[error("cloud game {0} has no revision {1}")]
    NoRevision(String, u64),
    #[error("{0} is being played; its saves sync when the game exits")]
    Playing(String),
    #[error("{0} has no saves on this device to keep")]
    NoLocalSaves(String),
    #[error("{0} has no save files")]
    EmptyRestore(String),
    #[error("the cloud revision does not match the cloud state; keep one side")]
    Mismatch,
    #[error("the cloud saves are in a folder named {0}; pick a folder with that name")]
    FolderName(String),
}

impl SyncError {
    /// Returns whether trying again later can succeed: the cloud or a file could not be
    /// reached. Other errors stay until the setup changes.
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Cloud(_) | Self::Io { .. })
    }
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> SyncError + '_ {
    move |source| SyncError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Returns the action for local files `local`, the last sync `synced` and the cloud state.
/// Never uploads an empty set of files, or a set where a save path with files in the
/// cloud has none, so a save folder that went missing does not delete the saves on other
/// devices. Compares file names case-insensitively, so keys from Windows and Linux match.
pub fn decide(local: &Files, synced: Option<&Synced>, cloud: Option<&CloudState>) -> Action {
    let Some(cloud) = cloud else {
        return if local.is_empty() {
            Action::NoSaves
        } else {
            Action::Upload
        };
    };
    if same_files(local, &cloud.files) {
        return Action::Synced;
    }
    if local.is_empty() {
        return Action::Download;
    }
    let Some(synced) = synced else {
        return Action::Conflict;
    };
    let local_changed = !same_files(local, &synced.files);
    let cloud_changed = cloud.revision != synced.revision;
    match (local_changed, cloud_changed) {
        (true, false) if drops_a_save_path(local, &cloud.files) => Action::Conflict,
        (true, false) => Action::Upload,
        (false, true) => Action::Download,
        _ => Action::Conflict,
    }
}

/// Returns whether `a` and `b` hold the same files, with keys compared case-insensitively.
fn same_files(a: &Files, b: &Files) -> bool {
    let fold = |files: &Files| -> BTreeMap<String, FileInfo> {
        files
            .iter()
            .map(|(k, v)| (k.to_lowercase(), v.clone()))
            .collect()
    };
    a.len() == b.len() && fold(a) == fold(b)
}

/// Returns whether a save path that has files in `cloud` has none in `local`.
fn drops_a_save_path(local: &Files, cloud: &Files) -> bool {
    let index = |key: &String| key.split_once('/').map(|(i, _)| i.to_owned());
    let local: BTreeSet<String> = local.keys().filter_map(index).collect();
    cloud.keys().filter_map(index).any(|i| !local.contains(&i))
}

/// Returns a sync ID made from `name` (lowercase letters and digits joined by `-`) that is
/// not in `taken`.
pub fn new_sync_id(name: &str, taken: &BTreeSet<String>) -> String {
    let mut base = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            base.push(c);
        } else if !base.is_empty() && !base.ends_with('-') {
            base.push('-');
        }
    }
    let base = match base.trim_end_matches('-') {
        "" => "game".to_owned(),
        b => b.to_owned(),
    };
    let mut id = base.clone();
    let mut n = 2;
    while taken.contains(&id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

fn check_id(id: &str) -> Result<(), SyncError> {
    let valid = !id.is_empty()
        && !id.starts_with('-')
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if valid {
        Ok(())
    } else {
        Err(SyncError::BadId(id.to_owned()))
    }
}

/// A store and the local settings a [`Syncer`] needs, built from the config file.
pub struct SyncSetup {
    pub store: Box<dyn Store>,
    pub data_dir: PathBuf,
    pub device: String,
    pub keep: usize,
}

impl SyncSetup {
    /// Builds the setup the sync settings describe.
    pub fn new(settings: &SyncSettings) -> Result<Self, SetupError> {
        Ok(Self {
            store: cloud::open(settings)?,
            data_dir: data_dir().ok_or(SetupError::NoDataDir)?,
            device: settings.device.clone().unwrap_or_else(default_device_name),
            keep: settings.keep.unwrap_or(DEFAULT_KEEP),
        })
    }

    pub fn syncer(&self) -> Syncer<'_> {
        Syncer::new(
            self.store.as_ref(),
            self.data_dir.clone(),
            self.device.clone(),
            self.keep,
        )
    }
}

/// Syncs games between this device and one store.
pub struct Syncer<'a> {
    store: &'a dyn Store,
    data_dir: PathBuf,
    device: String,
    keep: usize,
}

impl<'a> Syncer<'a> {
    /// Builds a syncer that keeps local state in `data_dir` (see [`data_dir`]) and keeps
    /// `keep` revisions and backups per game (at least 1).
    pub fn new(store: &'a dyn Store, data_dir: PathBuf, device: String, keep: usize) -> Self {
        Self {
            store,
            data_dir,
            device,
            keep: keep.max(1),
        }
    }

    /// Returns the games in the cloud folder by sync ID.
    pub fn cloud_games(&self) -> Result<BTreeMap<String, GameInfo>, SyncError> {
        let ids: Vec<String> = self
            .store
            .list("games")?
            .into_iter()
            .filter(|id| check_id(id).is_ok())
            .collect();
        let infos = parallel_map(&ids, |id| {
            self.read_json::<GameInfo>(&format!("games/{id}/game.json"))
        });
        let mut games = BTreeMap::new();
        for (id, info) in ids.into_iter().zip(infos) {
            if let Some(info) = info? {
                games.insert(id, info);
            }
        }
        Ok(games)
    }

    /// Returns the games synced on this device, sorted by sync ID.
    pub fn local_games(&self) -> Result<Vec<LocalGame>, SyncError> {
        let dir = self.data_dir.join("sync");
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(SyncError::Io { path: dir, source }),
        };
        let mut ids: Vec<String> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                name.strip_suffix(".json").map(str::to_owned)
            })
            .filter(|id| check_id(id).is_ok())
            .collect();
        ids.sort();
        ids.iter().map(|id| self.local_game(id)).collect()
    }

    /// Returns the local state of game `id`.
    pub fn local_game(&self, id: &str) -> Result<LocalGame, SyncError> {
        check_id(id)?;
        let path = self.local_path(id);
        let data = match fs::read(&path) {
            Ok(data) => data,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(SyncError::NotSynced(id.to_owned()));
            }
            Err(source) => return Err(SyncError::Io { path, source }),
        };
        serde_json::from_slice(&data).map_err(|e| SyncError::Format {
            path: path.display().to_string(),
            message: e.to_string(),
        })
    }

    /// Turns on sync for cloud game `id` with this device's `save_paths`, for the shortcut
    /// `app_id`. Writes `game.json` when the cloud game does not exist; otherwise its save
    /// path count must match. The first [`Syncer::sync`] decides which saves to keep.
    pub fn enable(
        &self,
        id: &str,
        info: &GameInfo,
        save_paths: Vec<PathBuf>,
        app_id: Option<u32>,
    ) -> Result<LocalGame, SyncError> {
        check_id(id)?;
        if self.local_path(id).exists() {
            return Err(SyncError::AlreadySynced(id.to_owned()));
        }
        let game_path = format!("games/{id}/game.json");
        let info = match self.read_json::<GameInfo>(&game_path)? {
            Some(cloud) => cloud,
            None => {
                self.write_json(&game_path, info)?;
                info.clone()
            }
        };
        if info.save_paths.len() != save_paths.len() {
            return Err(SyncError::PathCount {
                id: id.to_owned(),
                cloud: info.save_paths.len(),
                local: save_paths.len(),
            });
        }
        let game = LocalGame {
            sync_id: id.to_owned(),
            name: info.name,
            save_paths,
            synced: None,
            app_id,
            session_open: false,
        };
        self.save_local(&game)?;
        Ok(game)
    }

    /// Turns off sync for `id` on this device. Local saves, backups and the cloud game stay.
    pub fn disable(&self, id: &str) -> Result<(), SyncError> {
        check_id(id)?;
        let path = self.local_path(id);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Err(SyncError::NotSynced(id.to_owned()))
            }
            Err(source) => Err(SyncError::Io { path, source }),
        }
    }

    /// Sets this device's save paths for `id` and clears its last sync. The next sync then
    /// works as a first sync: it downloads when the new paths have no files and is a
    /// conflict when their files differ from the cloud. Keeping the last sync would make
    /// different files look like a local change and upload them. Files in the old paths
    /// stay. Refuses while the game runs, when the number of paths changes, and when a
    /// cloud file has no place in the new paths: file keys include the save folder's
    /// name, so the folder must have the name the cloud files use.
    pub fn set_save_paths(
        &self,
        id: &str,
        save_paths: Vec<PathBuf>,
    ) -> Result<LocalGame, SyncError> {
        self.check_not_playing(id)?;
        let mut game = self.local_game(id)?;
        if save_paths.len() != game.save_paths.len() {
            return Err(SyncError::PathCount {
                id: id.to_owned(),
                cloud: game.save_paths.len(),
                local: save_paths.len(),
            });
        }
        let cloud = self.cloud_state(id)?;
        let keys = cloud.iter().flat_map(|c| c.files.keys());
        if let Some(key) = keys
            .into_iter()
            .find(|k| local_path(&save_paths, k).is_none())
        {
            let folder = key.split('/').nth(1).unwrap_or(key);
            return Err(SyncError::FolderName(folder.to_owned()));
        }
        game.save_paths = save_paths;
        game.synced = None;
        self.save_local(&game)?;
        Ok(game)
    }

    /// Returns what [`Syncer::sync`] would do for `id`. Writes nothing.
    pub fn check(&self, id: &str) -> Result<Check, SyncError> {
        let game = self.local_game(id)?;
        let local = hash_files(&read_local(&game.save_paths)?);
        let cloud = self.cloud_state(id)?;
        Ok(checked(&game, local, cloud))
    }

    /// Uploads or downloads the saves of `id` as [`decide`] says. A conflict changes
    /// nothing and returns [`Outcome::Conflict`].
    pub fn sync(&self, id: &str) -> Result<Outcome, SyncError> {
        self.sync_checked(id).map(|(outcome, _)| outcome)
    }

    /// Works like [`Syncer::sync`] and also returns the check after the sync. Reads the
    /// cloud state once.
    pub fn sync_checked(&self, id: &str) -> Result<(Outcome, Check), SyncError> {
        self.check_not_playing(id)?;
        let mut game = self.local_game(id)?;
        let local = read_local(&game.save_paths)?;
        let hashes = hash_files(&local);
        let cloud = self.cloud_state(id)?;
        let (outcome, hashes, cloud) = match decide(&hashes, game.synced.as_ref(), cloud.as_ref()) {
            Action::NoSaves => (Outcome::NoSaves, hashes, cloud),
            Action::Conflict => (Outcome::Conflict, hashes, cloud),
            Action::Synced => {
                if let Some(cloud) = &cloud {
                    self.record(&mut game, cloud.revision, hashes.clone())?;
                }
                (Outcome::Synced, hashes, cloud)
            }
            Action::Upload => {
                let state = self.upload(&mut game, &local, cloud.as_ref())?;
                (Outcome::Uploaded(state.revision), hashes, Some(state))
            }
            Action::Download => {
                let cloud = cloud.expect("download needs a cloud state");
                let reason = format!("before revision {}", cloud.revision);
                match self.download(&mut game, &local, &cloud, &reason) {
                    Ok(hashes) => (Outcome::Downloaded(cloud.revision), hashes, Some(cloud)),
                    Err(SyncError::Mismatch) => {
                        let check = Check {
                            action: Action::Conflict,
                            local: hashes,
                            cloud: Some(cloud),
                        };
                        return Ok((Outcome::Conflict, check));
                    }
                    Err(err) => return Err(err),
                }
            }
        };
        let check = checked(&game, hashes, cloud);
        if check.action == Action::Synced || check.action == Action::NoSaves {
            self.close_session(&mut game)?;
        }
        Ok((outcome, check))
    }

    /// Checks `id` and uploads when only the local saves changed and the game is not
    /// running. Returns the uploaded revision, if any, and the check after the upload.
    /// Reads the cloud state once.
    pub fn check_and_upload(&self, id: &str) -> Result<(Option<u64>, Check), SyncError> {
        let mut game = self.local_game(id)?;
        let local = read_local(&game.save_paths)?;
        let hashes = hash_files(&local);
        let cloud = self.cloud_state(id)?;
        let check = checked(&game, hashes, cloud);
        if check.action == Action::Synced && !self.is_playing(id) {
            self.close_session(&mut game)?;
        }
        if check.action != Action::Upload || self.is_playing(id) {
            return Ok((None, check));
        }
        let state = self.upload(&mut game, &local, check.cloud.as_ref())?;
        Ok((
            Some(state.revision),
            checked(&game, check.local, Some(state)),
        ))
    }

    /// Keeps one side of a conflict. Backs up the local saves first; the cloud side stays
    /// as a cloud revision.
    pub fn resolve(&self, id: &str, side: Side) -> Result<Outcome, SyncError> {
        self.check_not_playing(id)?;
        let mut game = self.local_game(id)?;
        let local = read_local(&game.save_paths)?;
        let cloud = self.cloud_state(id)?;
        match (side, cloud) {
            (Side::Cloud, Some(cloud)) => {
                self.download(&mut game, &local, &cloud, "conflict, kept cloud")?;
                Ok(Outcome::Downloaded(cloud.revision))
            }
            (Side::Cloud, None) => Ok(Outcome::NoSaves),
            (Side::Local, _) if local.is_empty() => Err(SyncError::NoLocalSaves(id.to_owned())),
            (Side::Local, cloud) => {
                self.backup(&game, &local, "conflict, kept this device")?;
                let state = self.upload(&mut game, &local, cloud.as_ref())?;
                Ok(Outcome::Uploaded(state.revision))
            }
        }
    }

    /// Returns the cloud revisions kept for `id`, newest first.
    pub fn revisions(&self, id: &str) -> Result<Vec<RevisionInfo>, SyncError> {
        check_id(id)?;
        Ok(self.cloud_state(id)?.map(|s| s.history).unwrap_or_default())
    }

    /// Returns the local backups of `id`, newest first.
    pub fn backups(&self, id: &str) -> Result<Vec<Backup>, SyncError> {
        check_id(id)?;
        let mut backups = Vec::new();
        for path in self.backup_files(id)?.into_iter().rev() {
            let data = fs::read(&path).map_err(io_err(&path))?;
            let reason = zip::ZipArchive::new(Cursor::new(data))
                .map(|z| String::from_utf8_lossy(z.comment()).into_owned())
                .unwrap_or_default();
            backups.push(Backup { path, reason });
        }
        Ok(backups)
    }

    /// Replaces the local saves of `id` with `backup` and uploads them as a new revision.
    /// Backs up the current saves first.
    pub fn restore_backup(&self, id: &str, backup: &Path) -> Result<Outcome, SyncError> {
        let data = fs::read(backup).map_err(io_err(backup))?;
        self.restore(id, &data, &backup.display().to_string(), "before restore")
    }

    /// Replaces the local saves of `id` with cloud revision `revision` and uploads them as
    /// a new revision. Backs up the current saves first.
    pub fn restore_revision(&self, id: &str, revision: u64) -> Result<Outcome, SyncError> {
        check_id(id)?;
        let path = format!("games/{id}/revs/{revision}.zip");
        let data = self
            .store
            .read(&path)?
            .ok_or_else(|| SyncError::NoRevision(id.to_owned(), revision))?;
        self.restore(
            id,
            &data,
            &path,
            &format!("before restoring revision {revision}"),
        )
    }

    fn restore(
        &self,
        id: &str,
        zip: &[u8],
        source: &str,
        reason: &str,
    ) -> Result<Outcome, SyncError> {
        self.check_not_playing(id)?;
        let mut game = self.local_game(id)?;
        let restored = unzip(zip, source, &game.save_paths)?;
        if restored.is_empty() {
            return Err(SyncError::EmptyRestore(source.to_owned()));
        }
        let local = read_local(&game.save_paths)?;
        self.backup(&game, &local, reason)?;
        write_local(&game.save_paths, &local, &restored)?;
        let local = read_local(&game.save_paths)?;
        let cloud = self.cloud_state(id)?;
        let state = self.upload(&mut game, &local, cloud.as_ref())?;
        Ok(Outcome::Uploaded(state.revision))
    }

    /// Writes `revs/<n>.zip`, then `state.json`, then deletes the revisions that fell out
    /// of the history. Returns the new cloud state.
    fn upload(
        &self,
        game: &mut LocalGame,
        local: &BTreeMap<String, Vec<u8>>,
        cloud: Option<&CloudState>,
    ) -> Result<CloudState, SyncError> {
        let id = game.sync_id.clone();
        let last = cloud
            .map(|c| c.revision)
            .max(game.synced.as_ref().map(|s| s.revision))
            .unwrap_or(0);
        let revision = last + 1;
        self.store
            .write(&format!("games/{id}/revs/{revision}.zip"), &zip(local, "")?)?;
        let time = jiff::Timestamp::now().to_string();
        let mut history = vec![RevisionInfo {
            revision,
            device: self.device.clone(),
            time: time.clone(),
        }];
        history.extend(cloud.map(|c| c.history.clone()).unwrap_or_default());
        let dropped = history.split_off(self.keep.min(history.len()));
        let files = hash_files(local);
        let state = CloudState {
            revision,
            files: files.clone(),
            device: self.device.clone(),
            time,
            history,
        };
        self.write_json(&format!("games/{id}/state.json"), &state)?;
        self.record(game, revision, files)?;
        for old in dropped {
            self.store
                .delete(&format!("games/{id}/revs/{}.zip", old.revision))?;
        }
        self.close_session(game)?;
        Ok(state)
    }

    /// Returns the open session of `id` that another device wrote: that device started
    /// the game and has not uploaded its saves yet.
    pub fn other_session(&self, id: &str) -> Result<Option<Session>, SyncError> {
        check_id(id)?;
        let session: Option<Session> = self.read_json(&format!("games/{id}/session.json"))?;
        Ok(session.filter(|s| s.device != self.device))
    }

    /// Writes this device's `session.json` for `id`. A sync that leaves local and cloud
    /// saves equal removes it.
    pub fn open_session(&self, id: &str) -> Result<(), SyncError> {
        let mut game = self.local_game(id)?;
        let session = Session {
            device: self.device.clone(),
            time: jiff::Timestamp::now().to_string(),
        };
        self.write_json(&format!("games/{id}/session.json"), &session)?;
        game.session_open = true;
        self.save_local(&game)
    }

    /// Deletes the `session.json` this device wrote for `game`, if any.
    fn close_session(&self, game: &mut LocalGame) -> Result<(), SyncError> {
        if !game.session_open {
            return Ok(());
        }
        self.store
            .delete(&format!("games/{}/session.json", game.sync_id))?;
        game.session_open = false;
        self.save_local(game)
    }

    fn download(
        &self,
        game: &mut LocalGame,
        local: &BTreeMap<String, Vec<u8>>,
        cloud: &CloudState,
        reason: &str,
    ) -> Result<Files, SyncError> {
        let path = format!("games/{}/revs/{}.zip", game.sync_id, cloud.revision);
        let data = self
            .store
            .read(&path)?
            .ok_or_else(|| SyncError::NoRevision(game.sync_id.clone(), cloud.revision))?;
        let remote = unzip(&data, &path, &game.save_paths)?;
        let hashes = hash_files(&remote);
        if !same_files(&hashes, &cloud.files) {
            return Err(SyncError::Mismatch);
        }
        self.backup(game, local, reason)?;
        write_local(&game.save_paths, local, &remote)?;
        self.record(game, cloud.revision, hashes.clone())?;
        Ok(hashes)
    }

    fn record(&self, game: &mut LocalGame, revision: u64, files: Files) -> Result<(), SyncError> {
        let synced = Synced { revision, files };
        if game.synced.as_ref() != Some(&synced) {
            game.synced = Some(synced);
            self.save_local(game)?;
        }
        Ok(())
    }

    /// Zips `local` into `save-backups/<id>/` and deletes backups beyond `keep`. Does
    /// nothing when `local` is empty.
    fn backup(
        &self,
        game: &LocalGame,
        local: &BTreeMap<String, Vec<u8>>,
        reason: &str,
    ) -> Result<(), SyncError> {
        if local.is_empty() {
            return Ok(());
        }
        let dir = self.data_dir.join("save-backups").join(&game.sync_id);
        fs::create_dir_all(&dir).map_err(io_err(&dir))?;
        let stamp = jiff::Zoned::now().strftime("%Y%m%d-%H%M%S-%3f").to_string();
        let mut path = dir.join(format!("{stamp}.zip"));
        let mut n = 1;
        while path.exists() {
            path = dir.join(format!("{stamp}-{n}.zip"));
            n += 1;
        }
        write_atomic(&path, &zip(local, reason)?)?;
        let files = self.backup_files(&game.sync_id)?;
        for old in files.iter().take(files.len().saturating_sub(self.keep)) {
            fs::remove_file(old).map_err(io_err(old))?;
        }
        Ok(())
    }

    /// Returns the backup zips of `id`, oldest first.
    fn backup_files(&self, id: &str) -> Result<Vec<PathBuf>, SyncError> {
        let dir = self.data_dir.join("save-backups").join(id);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(SyncError::Io { path: dir, source }),
        };
        let mut files: Vec<((String, u32), PathBuf)> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter_map(|p| {
                let (stamp, n) = split_stamp(p.file_name()?.to_str()?.strip_suffix(".zip")?)?;
                Some(((stamp.to_owned(), n), p))
            })
            .collect();
        files.sort();
        Ok(files.into_iter().map(|(_, p)| p).collect())
    }

    /// Marks `id` as being played until the returned guard drops. While marked, `sync`,
    /// `resolve` and the restores refuse, so no other process changes the saves under a
    /// running game. Fails with [`SyncError::Playing`] when another wrapper plays `id`.
    pub fn mark_playing(&self, id: &str) -> Result<PlayingGuard, SyncError> {
        check_id(id)?;
        self.check_not_playing(id)?;
        let path = self.playing_path(id);
        let mark = process_mark(std::process::id());
        write_atomic(&path, mark.as_bytes())?;
        Ok(PlayingGuard { path, mark })
    }

    /// Returns true while a `run` wrapper plays `id`. A mark left by a process that no
    /// longer runs does not count, also when the system gave its process ID to another
    /// process since.
    pub fn is_playing(&self, id: &str) -> bool {
        let Ok(text) = fs::read_to_string(self.playing_path(id)) else {
            return false;
        };
        let text = text.trim();
        let pid = text.split(' ').next().and_then(|p| p.parse::<u32>().ok());
        pid.is_some_and(|pid| process_mark(pid) == text)
    }

    fn check_not_playing(&self, id: &str) -> Result<(), SyncError> {
        if self.is_playing(id) {
            Err(SyncError::Playing(id.to_owned()))
        } else {
            Ok(())
        }
    }

    fn playing_path(&self, id: &str) -> PathBuf {
        self.data_dir.join("playing").join(format!("{id}.pid"))
    }

    fn cloud_state(&self, id: &str) -> Result<Option<CloudState>, SyncError> {
        self.read_json(&format!("games/{id}/state.json"))
    }

    fn local_path(&self, id: &str) -> PathBuf {
        self.data_dir.join("sync").join(format!("{id}.json"))
    }

    fn save_local(&self, game: &LocalGame) -> Result<(), SyncError> {
        let path = self.local_path(&game.sync_id);
        let data = serde_json::to_vec_pretty(game).expect("local state serializes");
        write_atomic(&path, &data)
    }

    fn read_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> Result<Option<T>, SyncError> {
        let Some(data) = self.store.read(path)? else {
            return Ok(None);
        };
        serde_json::from_slice(&data)
            .map(Some)
            .map_err(|e| SyncError::Format {
                path: format!("{}/{path}", self.store.describe()),
                message: e.to_string(),
            })
    }

    fn write_json<T: Serialize>(&self, path: &str, value: &T) -> Result<(), SyncError> {
        let data = serde_json::to_vec_pretty(value).expect("cloud state serializes");
        Ok(self.store.write(path, &data)?)
    }
}

/// Removes the playing mark of [`Syncer::mark_playing`] when dropped, unless another
/// process wrote the mark since.
pub struct PlayingGuard {
    path: PathBuf,
    mark: String,
}

impl Drop for PlayingGuard {
    fn drop(&mut self) {
        if fs::read_to_string(&self.path).is_ok_and(|t| t.trim() == self.mark) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Returns `<pid> <start time>` for a running process, or an empty string when `pid` does
/// not run. The start time tells a process apart from a later one with the same ID.
fn process_mark(pid: u32) -> String {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let id = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[id]),
        true,
        ProcessRefreshKind::nothing(),
    );
    system
        .process(id)
        .map(|p| format!("{pid} {}", p.start_time()))
        .unwrap_or_default()
}

/// Name prefix of the temp files [`write_atomic`] makes. Reading the save folders skips
/// it, so a temp file left by a crash is never synced.
const TEMP_PREFIX: &str = ".steamshelve-";

fn write_atomic(path: &Path, data: &[u8]) -> Result<(), SyncError> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(io_err(dir))?;
    let mut temp = tempfile::Builder::new()
        .prefix(TEMP_PREFIX)
        .tempfile_in(dir)
        .map_err(io_err(dir))?;
    temp.write_all(data).map_err(io_err(path))?;
    temp.persist(path).map_err(|e| io_err(path)(e.error))?;
    Ok(())
}

/// A save path split into a folder without wildcards and the name patterns below it.
/// `<dir>/Saves` gives `<dir>` and `["Saves"]`, so a folder, a file and a glob are read the
/// same way: every file whose first path parts below `base` match `parts`.
struct Pattern {
    base: PathBuf,
    parts: Vec<String>,
}

impl Pattern {
    fn new(path: &Path) -> Self {
        let components: Vec<Component> = path.components().collect();
        let last = components.len().saturating_sub(1);
        let split = components
            .iter()
            .position(|c| has_wildcard(&c.as_os_str().to_string_lossy()))
            .map_or(last, |i| i.min(last));
        let base: PathBuf = components[..split].iter().collect();
        let parts = components[split..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        Self { base, parts }
    }

    /// Returns whether a path `depth` parts below `base` with last part `name` can match.
    fn part_matches(&self, depth: usize, name: &str, ignore_case: bool) -> bool {
        self.parts
            .get(depth)
            .is_none_or(|part| wildcard_match(part, name, ignore_case))
    }
}

fn has_wildcard(text: &str) -> bool {
    text.contains(['*', '?'])
}

/// Returns whether `name` matches `pattern`, where `*` matches any text and `?` one
/// character.
pub fn wildcard_match(pattern: &str, name: &str, ignore_case: bool) -> bool {
    let fold = |s: &str| -> Vec<char> {
        if ignore_case {
            s.chars().flat_map(char::to_lowercase).collect()
        } else {
            s.chars().collect()
        }
    };
    let (p, n) = (fold(pattern), fold(name));
    let (mut pi, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ni));
            pi += 1;
        } else if let Some((sp, sn)) = star {
            pi = sp + 1;
            ni = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Names match case-insensitively on Windows and case-sensitively elsewhere.
const IGNORE_CASE: bool = cfg!(windows);

/// Returns every file the save paths match. Missing folders give no files.
pub fn save_files(save_paths: &[PathBuf]) -> Result<Vec<PathBuf>, SyncError> {
    Ok(find_local(save_paths)?.into_values().collect())
}

/// Returns the contents of every file the save paths match, by key.
fn read_local(save_paths: &[PathBuf]) -> Result<BTreeMap<String, Vec<u8>>, SyncError> {
    find_local(save_paths)?
        .into_iter()
        .map(|(key, path)| {
            let data = fs::read(&path).map_err(io_err(&path))?;
            Ok((key, data))
        })
        .collect()
}

/// Returns the path of every file the save paths match, by key. Missing folders give no
/// files. Symlinked folders are not followed.
fn find_local(save_paths: &[PathBuf]) -> Result<BTreeMap<String, PathBuf>, SyncError> {
    fn walk(
        pattern: &Pattern,
        dir: &Path,
        depth: usize,
        prefix: &str,
        out: &mut BTreeMap<String, PathBuf>,
    ) -> Result<(), SyncError> {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotADirectory => return Ok(()),
            Err(source) => {
                return Err(SyncError::Io {
                    path: dir.to_path_buf(),
                    source,
                });
            }
        };
        for entry in entries {
            let entry = entry.map_err(io_err(dir))?;
            let path = entry.path();
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.starts_with(TEMP_PREFIX) || !pattern.part_matches(depth, &name, IGNORE_CASE) {
                continue;
            }
            let key = format!("{prefix}/{name}");
            let file_type = entry.file_type().map_err(io_err(&path))?;
            if file_type.is_dir() {
                walk(pattern, &path, depth + 1, &key, out)?;
            } else if depth + 1 >= pattern.parts.len() && path.is_file() {
                out.insert(key, path);
            }
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    for (i, path) in save_paths.iter().enumerate() {
        let pattern = Pattern::new(path);
        if pattern.parts.is_empty() || pattern.base.as_os_str().is_empty() {
            continue;
        }
        walk(&pattern, &pattern.base, 0, &i.to_string(), &mut out)?;
    }
    Ok(out)
}

/// Returns the check of `game` with local files `local` and cloud state `cloud`.
fn checked(game: &LocalGame, local: Files, cloud: Option<CloudState>) -> Check {
    Check {
        action: decide(&local, game.synced.as_ref(), cloud.as_ref()),
        local,
        cloud,
    }
}

fn hash_files(files: &BTreeMap<String, Vec<u8>>) -> Files {
    files
        .iter()
        .map(|(key, data)| {
            let hash = Sha256::digest(data)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let info = FileInfo {
                hash,
                size: data.len() as u64,
            };
            (key.clone(), info)
        })
        .collect()
}

/// Returns the path of file `key` for `save_paths`, or `None` when the key is not a plain
/// relative path that its save path matches. Matches ignore case, so keys written on
/// Windows are accepted on Linux.
fn local_path(save_paths: &[PathBuf], key: &str) -> Option<PathBuf> {
    let (index, rel) = key.split_once('/')?;
    let pattern = Pattern::new(save_paths.get(index.parse::<usize>().ok()?)?);
    let rel = Path::new(rel);
    let mut depth = 0;
    for component in rel.components() {
        let Component::Normal(name) = component else {
            return None;
        };
        if !pattern.part_matches(depth, &name.to_string_lossy(), true) {
            return None;
        }
        depth += 1;
    }
    (depth > 0 && depth >= pattern.parts.len()).then(|| pattern.base.join(rel))
}

/// Makes the files in `save_paths` equal `target`: writes changed files through a temp
/// file and a rename, and deletes the files of `current` that `target` lacks. Matches
/// keys case-insensitively and writes into the existing file or folder of another case,
/// so a key from another system never makes a second copy or deletes the file it wrote.
fn write_local(
    save_paths: &[PathBuf],
    current: &BTreeMap<String, Vec<u8>>,
    target: &BTreeMap<String, Vec<u8>>,
) -> Result<(), SyncError> {
    let by_fold: BTreeMap<String, &String> =
        current.keys().map(|k| (k.to_lowercase(), k)).collect();
    for (key, data) in target {
        let existing = by_fold.get(&key.to_lowercase()).copied();
        if existing.and_then(|k| current.get(k)) == Some(data) {
            continue;
        }
        let path = match existing {
            Some(existing) => local_path(save_paths, existing),
            None => local_path(save_paths, key).map(|p| existing_case(&p)),
        }
        .expect("keys were checked by unzip");
        write_atomic(&path, data)?;
    }
    let kept: BTreeSet<String> = target.keys().map(|k| k.to_lowercase()).collect();
    for key in current.keys().filter(|k| !kept.contains(&k.to_lowercase())) {
        if let Some(path) = local_path(save_paths, key) {
            fs::remove_file(&path).map_err(io_err(&path))?;
        }
    }
    Ok(())
}

/// Returns `path` with each part replaced by an existing entry of its folder whose name
/// differs only in case, when the part itself does not exist.
fn existing_case(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        let next = out.join(component);
        if fs::symlink_metadata(&next).is_ok() || !matches!(component, Component::Normal(_)) {
            out = next;
            continue;
        }
        let wanted = component.as_os_str().to_string_lossy().to_lowercase();
        let found = fs::read_dir(&out).ok().and_then(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|e| e.file_name())
                .find(|name| name.to_string_lossy().to_lowercase() == wanted)
        });
        out = match found {
            Some(name) => out.join(name),
            None => next,
        };
    }
    out
}

fn zip(files: &BTreeMap<String, Vec<u8>>, comment: &str) -> Result<Vec<u8>, SyncError> {
    let format = |e: zip::result::ZipError| SyncError::Format {
        path: "zip".to_owned(),
        message: e.to_string(),
    };
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (key, data) in files {
        writer.start_file(key, options).map_err(format)?;
        writer.write_all(data).map_err(|e| format(e.into()))?;
    }
    writer.set_comment(comment).map_err(format)?;
    Ok(writer.finish().map_err(format)?.into_inner())
}

/// Returns the files in zip `data` by key. Fails on entries that `save_paths` do not match.
fn unzip(
    data: &[u8],
    source: &str,
    save_paths: &[PathBuf],
) -> Result<BTreeMap<String, Vec<u8>>, SyncError> {
    let format = |message: String| SyncError::Format {
        path: source.to_owned(),
        message,
    };
    let mut archive = zip::ZipArchive::new(Cursor::new(data)).map_err(|e| format(e.to_string()))?;
    let mut files = BTreeMap::new();
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|e| format(e.to_string()))?;
        if file.is_dir() {
            continue;
        }
        let key = file.name().map_err(|e| format(e.to_string()))?.into_owned();
        if local_path(save_paths, &key).is_none() {
            return Err(format(format!("entry {key:?} is outside the save folders")));
        }
        let mut contents = Vec::new();
        file.read_to_end(&mut contents)
            .map_err(|e| format(e.to_string()))?;
        files.insert(key, contents);
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::FolderStore;

    struct Device {
        data: tempfile::TempDir,
        saves: tempfile::TempDir,
        name: &'static str,
    }

    impl Device {
        fn new(name: &'static str) -> Self {
            Self {
                data: tempfile::tempdir().unwrap(),
                saves: tempfile::tempdir().unwrap(),
                name,
            }
        }

        fn syncer<'a>(&self, store: &'a FolderStore) -> Syncer<'a> {
            Syncer::new(store, self.data.path().to_path_buf(), self.name.into(), 3)
        }

        fn save_dir(&self) -> PathBuf {
            self.saves.path().join("Saves")
        }

        fn write(&self, rel: &str, text: &str) {
            let path = self.save_dir().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn read(&self, rel: &str) -> Option<String> {
            fs::read_to_string(self.save_dir().join(rel)).ok()
        }

        fn enable(&self, store: &FolderStore) {
            let info = GameInfo {
                name: "Cuphead".into(),
                save_paths: vec!["<home>/Saves".into()],
            };
            self.syncer(store)
                .enable("cuphead", &info, vec![self.save_dir()], None)
                .unwrap();
        }
    }

    fn store() -> (tempfile::TempDir, FolderStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = FolderStore::new(dir.path().join("SteamShelve"));
        (dir, store)
    }

    fn files(pairs: &[(&str, &str)]) -> Files {
        pairs
            .iter()
            .map(|(k, h)| {
                let info = FileInfo {
                    hash: (*h).into(),
                    size: 1,
                };
                ((*k).to_owned(), info)
            })
            .collect()
    }

    fn cloud(revision: u64, files: Files) -> CloudState {
        CloudState {
            revision,
            files,
            device: "pc".into(),
            time: String::new(),
            history: Vec::new(),
        }
    }

    #[test]
    fn decide_covers_every_case() {
        let a = files(&[("0/a", "1")]);
        let b = files(&[("0/a", "2")]);
        let c = files(&[("0/a", "3")]);
        let empty = Files::new();
        let synced = |revision, files: &Files| Synced {
            revision,
            files: files.clone(),
        };

        assert_eq!(decide(&empty, None, None), Action::NoSaves);
        assert_eq!(decide(&a, None, None), Action::Upload);
        assert_eq!(decide(&a, None, Some(&cloud(1, a.clone()))), Action::Synced);
        assert_eq!(
            decide(&a, None, Some(&cloud(1, b.clone()))),
            Action::Conflict
        );
        assert_eq!(
            decide(&empty, None, Some(&cloud(1, b.clone()))),
            Action::Download
        );

        let s = synced(1, &a);
        assert_eq!(
            decide(&a, Some(&s), Some(&cloud(1, a.clone()))),
            Action::Synced
        );
        assert_eq!(
            decide(&b, Some(&s), Some(&cloud(1, a.clone()))),
            Action::Upload
        );
        assert_eq!(
            decide(&a, Some(&s), Some(&cloud(2, b.clone()))),
            Action::Download
        );
        assert_eq!(
            decide(&c, Some(&s), Some(&cloud(2, b.clone()))),
            Action::Conflict
        );
        assert_eq!(
            decide(&b, Some(&s), Some(&cloud(2, b.clone()))),
            Action::Synced
        );
        assert_eq!(
            decide(&empty, Some(&s), Some(&cloud(1, a.clone()))),
            Action::Download
        );
        assert_eq!(decide(&b, Some(&s), None), Action::Upload);
    }

    #[test]
    fn sync_ids_are_slugs_and_unique() {
        let mut taken = BTreeSet::new();
        assert_eq!(
            new_sync_id("Hollow Knight: Silksong", &taken),
            "hollow-knight-silksong"
        );
        assert_eq!(new_sync_id("  ***  ", &taken), "game");
        taken.insert("cuphead".to_owned());
        taken.insert("cuphead-2".to_owned());
        assert_eq!(new_sync_id("Cuphead", &taken), "cuphead-3");
        assert!(check_id("../x").is_err());
        assert!(check_id("Cuphead").is_err());
        assert!(check_id("cuphead-2").is_ok());
    }

    #[test]
    fn saves_move_between_two_devices() {
        let (_dir, store) = store();
        let pc = Device::new("pc");
        let deck = Device::new("deck");

        pc.enable(&store);
        assert_eq!(pc.syncer(&store).sync("cuphead").unwrap(), Outcome::NoSaves);
        pc.write("slot1.sav", "pc 1");
        pc.write("sub/options.ini", "x");
        assert_eq!(
            pc.syncer(&store).sync("cuphead").unwrap(),
            Outcome::Uploaded(1)
        );
        assert_eq!(pc.syncer(&store).sync("cuphead").unwrap(), Outcome::Synced);

        deck.enable(&store);
        assert_eq!(
            deck.syncer(&store).check("cuphead").unwrap().action,
            Action::Download
        );
        assert_eq!(
            deck.syncer(&store).sync("cuphead").unwrap(),
            Outcome::Downloaded(1)
        );
        assert_eq!(deck.read("slot1.sav").as_deref(), Some("pc 1"));
        assert_eq!(deck.read("sub/options.ini").as_deref(), Some("x"));

        deck.write("slot1.sav", "deck 2");
        fs::remove_file(deck.save_dir().join("sub/options.ini")).unwrap();
        assert_eq!(
            deck.syncer(&store).sync("cuphead").unwrap(),
            Outcome::Uploaded(2)
        );

        assert_eq!(
            pc.syncer(&store).sync("cuphead").unwrap(),
            Outcome::Downloaded(2)
        );
        assert_eq!(pc.read("slot1.sav").as_deref(), Some("deck 2"));
        assert_eq!(pc.read("sub/options.ini"), None);
        let backups = pc.syncer(&store).backups("cuphead").unwrap();
        assert_eq!(backups.len(), 1);
        assert_eq!(backups[0].reason, "before revision 2");
    }

    #[test]
    fn conflict_changes_nothing_until_resolved() {
        let (_dir, store) = store();
        let pc = Device::new("pc");
        let deck = Device::new("deck");
        pc.enable(&store);
        pc.write("slot1.sav", "base");
        pc.syncer(&store).sync("cuphead").unwrap();
        deck.enable(&store);
        deck.syncer(&store).sync("cuphead").unwrap();

        pc.write("slot1.sav", "pc");
        deck.write("slot1.sav", "deck");
        pc.syncer(&store).sync("cuphead").unwrap();
        assert_eq!(
            deck.syncer(&store).sync("cuphead").unwrap(),
            Outcome::Conflict
        );
        assert_eq!(deck.read("slot1.sav").as_deref(), Some("deck"));
        assert!(deck.syncer(&store).backups("cuphead").unwrap().is_empty());

        assert_eq!(
            deck.syncer(&store).resolve("cuphead", Side::Cloud).unwrap(),
            Outcome::Downloaded(2)
        );
        assert_eq!(deck.read("slot1.sav").as_deref(), Some("pc"));
        let backups = deck.syncer(&store).backups("cuphead").unwrap();
        assert_eq!(backups[0].reason, "conflict, kept cloud");

        deck.write("slot1.sav", "deck again");
        pc.write("slot1.sav", "pc again");
        deck.syncer(&store).sync("cuphead").unwrap();
        assert_eq!(
            pc.syncer(&store).sync("cuphead").unwrap(),
            Outcome::Conflict
        );
        assert_eq!(
            pc.syncer(&store).resolve("cuphead", Side::Local).unwrap(),
            Outcome::Uploaded(4)
        );
        let revisions = pc.syncer(&store).revisions("cuphead").unwrap();
        assert_eq!(
            revisions.iter().map(|r| r.revision).collect::<Vec<_>>(),
            [4, 3, 2]
        );
        assert_eq!(revisions[1].device, "deck");
    }

    #[test]
    fn first_sync_with_different_saves_is_a_conflict() {
        let (_dir, store) = store();
        let pc = Device::new("pc");
        let deck = Device::new("deck");
        pc.enable(&store);
        pc.write("slot1.sav", "pc");
        pc.syncer(&store).sync("cuphead").unwrap();

        deck.write("slot1.sav", "deck");
        deck.enable(&store);
        assert_eq!(
            deck.syncer(&store).sync("cuphead").unwrap(),
            Outcome::Conflict
        );

        let same = Device::new("same");
        same.write("slot1.sav", "pc");
        same.enable(&store);
        assert_eq!(
            same.syncer(&store).sync("cuphead").unwrap(),
            Outcome::Synced
        );
    }

    #[test]
    fn a_new_save_folder_syncs_as_a_first_sync() {
        let (_dir, store) = store();
        let pc = Device::new("pc");
        pc.enable(&store);
        pc.write("slot1.sav", "pc");
        pc.syncer(&store).sync("cuphead").unwrap();

        let deck = Device::new("deck");
        deck.enable(&store);
        deck.write("slot1.sav", "deck");
        let syncer = deck.syncer(&store);
        assert_eq!(syncer.sync("cuphead").unwrap(), Outcome::Conflict);
        syncer.resolve("cuphead", Side::Cloud).unwrap();
        assert_eq!(deck.read("slot1.sav").as_deref(), Some("pc"));

        let root = tempfile::tempdir().unwrap();
        let wrong = root.path().join("Other");
        assert!(matches!(
            syncer.set_save_paths("cuphead", vec![wrong]),
            Err(SyncError::FolderName(name)) if name == "Saves"
        ));
        let other = root.path().join("new").join("Saves");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("slot1.sav"), "new game").unwrap();
        let game = syncer
            .set_save_paths("cuphead", vec![other.clone()])
            .unwrap();
        assert_eq!(game.synced, None);
        assert_eq!(syncer.sync("cuphead").unwrap(), Outcome::Conflict);
        assert_eq!(deck.read("slot1.sav").as_deref(), Some("pc"));

        // A picked folder exists; the download keeps its case on Linux.
        let empty = root.path().join("empty").join("saves");
        fs::create_dir_all(&empty).unwrap();
        syncer
            .set_save_paths("cuphead", vec![empty.clone()])
            .unwrap();
        assert_eq!(syncer.sync("cuphead").unwrap(), Outcome::Downloaded(1));
        assert_eq!(fs::read_to_string(empty.join("slot1.sav")).unwrap(), "pc");

        let two = vec![empty, other];
        assert!(matches!(
            syncer.set_save_paths("cuphead", two),
            Err(SyncError::PathCount { .. })
        ));
    }

    #[test]
    fn old_revisions_and_backups_are_pruned() {
        let (_dir, store) = store();
        let pc = Device::new("pc");
        let deck = Device::new("deck");
        pc.enable(&store);
        deck.enable(&store);
        for n in 0..5 {
            pc.write("slot1.sav", &format!("pc {n}"));
            pc.syncer(&store).sync("cuphead").unwrap();
            deck.syncer(&store).sync("cuphead").unwrap();
        }
        assert_eq!(
            store.list("games/cuphead/revs").unwrap(),
            ["3.zip", "4.zip", "5.zip"]
        );
        assert_eq!(pc.syncer(&store).revisions("cuphead").unwrap().len(), 3);
        assert_eq!(deck.syncer(&store).backups("cuphead").unwrap().len(), 3);
        assert_eq!(
            deck.syncer(&store).backups("cuphead").unwrap()[0].reason,
            "before revision 5"
        );
    }

    #[test]
    fn restore_uploads_the_restored_saves() {
        let (_dir, store) = store();
        let pc = Device::new("pc");
        pc.enable(&store);
        pc.write("slot1.sav", "one");
        pc.syncer(&store).sync("cuphead").unwrap();
        pc.write("slot1.sav", "two");
        pc.write("extra.sav", "x");
        pc.syncer(&store).sync("cuphead").unwrap();

        assert_eq!(
            pc.syncer(&store).restore_revision("cuphead", 1).unwrap(),
            Outcome::Uploaded(3)
        );
        assert_eq!(pc.read("slot1.sav").as_deref(), Some("one"));
        assert_eq!(pc.read("extra.sav"), None);

        let backup = pc.syncer(&store).backups("cuphead").unwrap().remove(0);
        assert_eq!(backup.reason, "before restoring revision 1");
        assert_eq!(
            pc.syncer(&store)
                .restore_backup("cuphead", &backup.path)
                .unwrap(),
            Outcome::Uploaded(4)
        );
        assert_eq!(pc.read("slot1.sav").as_deref(), Some("two"));
        assert_eq!(pc.read("extra.sav").as_deref(), Some("x"));
        assert_eq!(pc.syncer(&store).sync("cuphead").unwrap(), Outcome::Synced);
    }

    #[test]
    fn enable_checks_the_cloud_game() {
        let (_dir, store) = store();
        let pc = Device::new("pc");
        pc.enable(&store);
        let syncer = pc.syncer(&store);
        assert!(matches!(
            syncer.enable(
                "cuphead",
                &GameInfo {
                    name: "x".into(),
                    save_paths: vec![]
                },
                vec![],
                None
            ),
            Err(SyncError::AlreadySynced(_))
        ));
        assert_eq!(syncer.cloud_games().unwrap()["cuphead"].name, "Cuphead");

        let deck = Device::new("deck");
        let two = vec![deck.save_dir(), deck.save_dir().join("b")];
        assert!(matches!(
            deck.syncer(&store).enable(
                "cuphead",
                &GameInfo {
                    name: "x".into(),
                    save_paths: vec![]
                },
                two,
                None
            ),
            Err(SyncError::PathCount {
                cloud: 1,
                local: 2,
                ..
            })
        ));

        syncer.disable("cuphead").unwrap();
        assert!(syncer.local_games().unwrap().is_empty());
        assert!(syncer.cloud_games().unwrap().contains_key("cuphead"));
    }

    #[test]
    fn unzip_refuses_entries_outside_the_save_paths() {
        let paths = vec![PathBuf::from("/saves/Game"), PathBuf::from("/saves/*.sav")];
        let one = &paths[..1];
        let zip_of = |key: &str| {
            let mut files = BTreeMap::new();
            files.insert(key.to_owned(), b"x".to_vec());
            (zip(&files, "").unwrap(), files)
        };
        assert!(unzip(&zip_of("0/Game/../escape.txt").0, "test", one).is_err());
        assert!(unzip(&zip_of("0/Other/a.sav").0, "test", one).is_err());
        assert!(unzip(&zip_of("1/a.sav").0, "test", one).is_err());
        assert!(unzip(&zip_of("1/a.txt").0, "test", &paths).is_err());
        let (data, files) = zip_of("1/a.sav");
        assert_eq!(unzip(&data, "test", &paths).unwrap(), files);
        let (data, files) = zip_of("0/game/sub/a.sav");
        assert_eq!(unzip(&data, "test", &paths).unwrap(), files);
    }

    #[test]
    fn save_paths_match_folders_files_and_globs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for rel in [
            "Saves/slot1.sav",
            "Saves/sub/slot2.sav",
            "game/save.dat",
            "game/other.dat",
            "game/a.ini",
            "game/b.ini",
            "users/123/remote/x.sav",
            "users/456/remote/y.sav",
            "users/456/local/z.sav",
        ] {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, rel).unwrap();
        }
        let paths = vec![
            root.join("Saves"),
            root.join("game/save.dat"),
            root.join("game/*.ini"),
            root.join("users/*/remote"),
            root.join("missing"),
        ];
        let keys: Vec<String> = read_local(&paths).unwrap().into_keys().collect();
        assert_eq!(
            keys,
            [
                "0/Saves/slot1.sav",
                "0/Saves/sub/slot2.sav",
                "1/save.dat",
                "2/a.ini",
                "2/b.ini",
                "3/123/remote/x.sav",
                "3/456/remote/y.sav",
            ]
        );
        assert_eq!(
            local_path(&paths, "3/789/remote/new.sav"),
            Some(root.join("users/789/remote/new.sav"))
        );
        assert_eq!(local_path(&paths, "3/789"), None);
    }

    #[test]
    fn parallel_map_keeps_the_order() {
        let items: Vec<u32> = (0..20).collect();
        assert_eq!(
            parallel_map(&items, |n| n * 2),
            (0..20).map(|n| n * 2).collect::<Vec<_>>()
        );
        assert!(parallel_map(&Vec::<u32>::new(), |n| *n).is_empty());
    }

    #[test]
    fn wildcards_match() {
        assert!(wildcard_match("*.sav", "slot1.sav", false));
        assert!(!wildcard_match("*.sav", "slot1.SAV", false));
        assert!(wildcard_match("*.sav", "slot1.SAV", true));
        assert!(wildcard_match("slot?.*", "slot1.sav", false));
        assert!(!wildcard_match("slot?", "slot12", false));
        assert!(wildcard_match("*", "", false));
        assert!(wildcard_match("a*b*c", "aXbYbc", false));
    }

    #[test]
    fn sync_returns_the_check_after_it() {
        let (_dir, store) = store();
        let pc = Device::new("pc");
        let deck = Device::new("deck");
        pc.enable(&store);
        deck.enable(&store);
        pc.write("slot1.sav", "pc 1");

        let (outcome, check) = pc.syncer(&store).sync_checked("cuphead").unwrap();
        assert_eq!(outcome, Outcome::Uploaded(1));
        assert_eq!(check.action, Action::Synced);
        assert_eq!(check.cloud.map(|c| c.revision), Some(1));

        let (outcome, check) = deck.syncer(&store).sync_checked("cuphead").unwrap();
        assert_eq!(outcome, Outcome::Downloaded(1));
        assert_eq!(check.action, Action::Synced);
        let fresh = deck.syncer(&store).check("cuphead").unwrap();
        assert_eq!(check.local, fresh.local);
        assert_eq!(fresh.action, Action::Synced);
    }

    #[test]
    fn a_session_stays_until_the_saves_are_uploaded() {
        let (_dir, store) = store();
        let pc = Device::new("pc");
        let deck = Device::new("deck");
        pc.enable(&store);
        deck.enable(&store);
        pc.write("slot1.sav", "pc 1");
        pc.syncer(&store).sync("cuphead").unwrap();

        pc.syncer(&store).open_session("cuphead").unwrap();
        assert_eq!(pc.syncer(&store).other_session("cuphead").unwrap(), None);
        let session = deck.syncer(&store).other_session("cuphead").unwrap();
        assert_eq!(session.map(|s| s.device), Some("pc".to_owned()));

        pc.write("slot1.sav", "pc 2");
        assert!(store.read("games/cuphead/session.json").unwrap().is_some());
        pc.syncer(&store).sync("cuphead").unwrap();
        assert_eq!(deck.syncer(&store).other_session("cuphead").unwrap(), None);
        assert!(
            !pc.syncer(&store)
                .local_game("cuphead")
                .unwrap()
                .session_open
        );

        pc.syncer(&store).open_session("cuphead").unwrap();
        assert_eq!(pc.syncer(&store).sync("cuphead").unwrap(), Outcome::Synced);
        assert_eq!(deck.syncer(&store).other_session("cuphead").unwrap(), None);
    }

    #[test]
    fn check_and_upload_only_uploads() {
        let (_dir, store) = store();
        let pc = Device::new("pc");
        let deck = Device::new("deck");
        pc.enable(&store);
        deck.enable(&store);
        pc.write("slot1.sav", "pc 1");

        let (uploaded, check) = pc.syncer(&store).check_and_upload("cuphead").unwrap();
        assert_eq!(uploaded, Some(1));
        assert_eq!(check.action, Action::Synced);
        assert_eq!(check.cloud.map(|c| c.revision), Some(1));

        let (uploaded, check) = deck.syncer(&store).check_and_upload("cuphead").unwrap();
        assert_eq!(uploaded, None);
        assert_eq!(check.action, Action::Download);
        assert_eq!(deck.read("slot1.sav"), None);

        pc.write("slot1.sav", "pc 2");
        let syncer = pc.syncer(&store);
        let guard = syncer.mark_playing("cuphead").unwrap();
        assert_eq!(
            syncer.check_and_upload("cuphead").unwrap().1.action,
            Action::Upload
        );
        drop(guard);
        assert_eq!(
            syncer.check_and_upload("cuphead").unwrap().1.action,
            Action::Synced
        );
    }

    #[test]
    fn a_played_game_is_not_synced() {
        let (_dir, store) = store();
        let pc = Device::new("pc");
        pc.enable(&store);
        pc.write("slot1.sav", "one");
        let syncer = pc.syncer(&store);
        let guard = syncer.mark_playing("cuphead").unwrap();
        assert!(syncer.is_playing("cuphead"));
        assert!(matches!(syncer.sync("cuphead"), Err(SyncError::Playing(_))));
        assert!(matches!(
            syncer.resolve("cuphead", Side::Local),
            Err(SyncError::Playing(_))
        ));
        drop(guard);
        assert!(!syncer.is_playing("cuphead"));
        assert_eq!(syncer.sync("cuphead").unwrap(), Outcome::Uploaded(1));

        let stale = pc.data.path().join("playing/cuphead.pid");
        fs::write(&stale, u32::MAX.to_string()).unwrap();
        assert!(!syncer.is_playing("cuphead"));
        let reused = format!("{} 1", std::process::id());
        fs::write(&stale, &reused).unwrap();
        assert!(!syncer.is_playing("cuphead"));

        let first = syncer.mark_playing("cuphead").unwrap();
        assert!(matches!(
            syncer.mark_playing("cuphead"),
            Err(SyncError::Playing(_))
        ));
        let mark = fs::read_to_string(&stale).unwrap();
        fs::write(&stale, "other").unwrap();
        drop(first);
        assert_eq!(fs::read_to_string(&stale).unwrap(), "other");
        assert!(!mark.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_download_keeps_the_letter_case_of_the_files_on_disk() {
        let (_dir, store) = store();
        let pc = Device::new("pc");
        let deck = Device::new("deck");
        pc.enable(&store);
        pc.write("Sub/Slot1.sav", "pc");
        pc.syncer(&store).sync("cuphead").unwrap();

        deck.write("sub/slot1.sav", "deck");
        deck.enable(&store);
        assert_eq!(
            deck.syncer(&store).resolve("cuphead", Side::Cloud).unwrap(),
            Outcome::Downloaded(1)
        );
        assert_eq!(deck.read("sub/slot1.sav").as_deref(), Some("pc"));
        assert!(!deck.save_dir().join("Sub").exists());
        assert_eq!(
            deck.syncer(&store).check("cuphead").unwrap().action,
            Action::Synced
        );
    }

    #[test]
    fn a_missing_save_folder_is_not_uploaded_as_deleted() {
        let (_dir, store) = store();
        let pc = Device::new("pc");
        let config = pc.saves.path().join("Config");
        let info = GameInfo {
            name: "Cuphead".into(),
            save_paths: vec!["<home>/Saves".into(), "<home>/Config".into()],
        };
        pc.syncer(&store)
            .enable("cuphead", &info, vec![pc.save_dir(), config.clone()], None)
            .unwrap();
        pc.write("slot1.sav", "1");
        fs::create_dir_all(&config).unwrap();
        fs::write(config.join("options.ini"), "a").unwrap();
        assert_eq!(
            pc.syncer(&store).sync("cuphead").unwrap(),
            Outcome::Uploaded(1)
        );

        fs::remove_dir_all(pc.save_dir()).unwrap();
        fs::write(config.join("options.ini"), "b").unwrap();
        assert_eq!(
            pc.syncer(&store).sync("cuphead").unwrap(),
            Outcome::Conflict
        );
        let state: CloudState = pc
            .syncer(&store)
            .read_json("games/cuphead/state.json")
            .unwrap()
            .unwrap();
        assert_eq!(state.revision, 1);
    }

    #[test]
    fn a_revision_that_does_not_match_the_cloud_state_is_a_conflict() {
        let (_dir, store) = store();
        let pc = Device::new("pc");
        let deck = Device::new("deck");
        pc.enable(&store);
        pc.write("slot1.sav", "pc");
        pc.syncer(&store).sync("cuphead").unwrap();
        let other = BTreeMap::from([("0/Saves/slot1.sav".to_owned(), b"other".to_vec())]);
        store
            .write("games/cuphead/revs/1.zip", &zip(&other, "").unwrap())
            .unwrap();

        deck.enable(&store);
        assert_eq!(
            deck.syncer(&store).sync("cuphead").unwrap(),
            Outcome::Conflict
        );
        assert_eq!(deck.read("slot1.sav"), None);
    }

    #[test]
    fn temp_files_are_not_save_files() {
        let pc = Device::new("pc");
        pc.write("slot1.sav", "1");
        pc.write(".steamshelve-abc", "half");
        let keys: Vec<String> = read_local(&[pc.save_dir()]).unwrap().into_keys().collect();
        assert_eq!(keys, ["0/Saves/slot1.sav"]);
    }

    #[test]
    fn keeping_an_empty_side_is_refused() {
        let (_dir, store) = store();
        let pc = Device::new("pc");
        let deck = Device::new("deck");
        pc.enable(&store);
        pc.write("slot1.sav", "pc");
        pc.syncer(&store).sync("cuphead").unwrap();

        deck.enable(&store);
        assert!(matches!(
            deck.syncer(&store).resolve("cuphead", Side::Local),
            Err(SyncError::NoLocalSaves(_))
        ));
        assert_eq!(
            deck.syncer(&store)
                .check("cuphead")
                .unwrap()
                .cloud
                .unwrap()
                .revision,
            1
        );
    }
}
