//! Reads and writes files in the save sync cloud folder: a plain folder or an rclone
//! remote. Paths are relative to the cloud folder and use `/`.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::config::SyncSettings;

/// Folder name of the cloud folder when none is set.
pub const DEFAULT_CLOUD_FOLDER: &str = "SteamShelve";

#[derive(Debug, thiserror::Error)]
pub enum CloudError {
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot run rclone ({}): {source}", rclone.display())]
    RcloneStart {
        rclone: PathBuf,
        source: std::io::Error,
    },
    #[error("rclone {command} failed: {message}")]
    Rclone { command: String, message: String },
    #[error("unexpected rclone output: {0}")]
    RcloneOutput(String),
    #[error("rclone already has a remote named {0}; pick another name")]
    RemoteExists(String),
    #[error("the browser sign-in did not finish within {} minutes", SIGN_IN_TIMEOUT.as_secs() / 60)]
    SignInTimeout,
    #[error("the cloud check was stopped")]
    Canceled,
}

/// How long a browser sign-in may take before rclone is stopped. A waiting rclone holds
/// port 53682, which every other sign-in needs.
pub const SIGN_IN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// The kind of store set in the config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreKind {
    Rclone,
    Folder,
}

impl StoreKind {
    /// Returns the kind named `text` (`rclone` or `folder`).
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "rclone" => Some(Self::Rclone),
            "folder" => Some(Self::Folder),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rclone => "rclone",
            Self::Folder => "folder",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("save sync has no store; set `store` in the [sync] table of the config file")]
    NoStore,
    #[error("the rclone store needs `remote` in the [sync] table")]
    NoRemote,
    #[error("rclone not found; install it or set `rclone` in the [sync] table")]
    NoRclone,
    #[error("the folder store needs `folder` in the [sync] table")]
    NoFolder,
    #[error("no data folder found for this user")]
    NoDataDir,
}

/// Returns the store the sync settings describe.
pub fn open(settings: &SyncSettings) -> Result<Box<dyn Store>, SetupError> {
    let cloud_folder = settings
        .cloud_folder
        .as_deref()
        .unwrap_or(DEFAULT_CLOUD_FOLDER);
    match settings.store.ok_or(SetupError::NoStore)? {
        StoreKind::Rclone => {
            let remote = settings.remote.as_deref().ok_or(SetupError::NoRemote)?;
            let rclone = find_rclone(settings.rclone.as_deref()).ok_or(SetupError::NoRclone)?;
            Ok(Box::new(RcloneStore::new(rclone, remote, cloud_folder)))
        }
        StoreKind::Folder => {
            let folder = settings.folder.as_ref().ok_or(SetupError::NoFolder)?;
            Ok(Box::new(FolderStore::new(folder.join(cloud_folder))))
        }
    }
}

/// Reads and writes files under a cloud folder. Implementations must be usable from a
/// background thread.
pub trait Store: Send + Sync {
    /// Returns the names of the files and folders directly in `dir`; empty when `dir` does
    /// not exist.
    fn list(&self, dir: &str) -> Result<Vec<String>, CloudError>;
    /// Returns the contents of `path`, or `None` when the file does not exist.
    fn read(&self, path: &str) -> Result<Option<Vec<u8>>, CloudError>;
    /// Writes `data` to `path`, replacing the file and creating its folders.
    fn write(&self, path: &str, data: &[u8]) -> Result<(), CloudError>;
    /// Deletes the file `path`. Does nothing when it does not exist.
    fn delete(&self, path: &str) -> Result<(), CloudError>;
    /// Returns a short description for messages, such as the folder or remote path.
    fn describe(&self) -> String;
    /// Returns the last warning the storage tool printed, such as rclone's advice about
    /// the remote's setup.
    fn notice(&self) -> Option<String> {
        None
    }
    /// While `canceled` is set, stops running transfers and fails new ones with
    /// [`CloudError::Canceled`]. Local folder stores ignore it.
    fn set_canceled(&self, _canceled: bool) {}
}

/// Stores files in a local folder, such as one synced by Syncthing or a Dropbox app.
#[derive(Debug, Clone)]
pub struct FolderStore {
    root: PathBuf,
}

impl FolderStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, path: &str) -> PathBuf {
        path.split('/')
            .filter(|p| !p.is_empty())
            .fold(self.root.clone(), |acc, part| acc.join(part))
    }
}

impl Store for FolderStore {
    fn list(&self, dir: &str) -> Result<Vec<String>, CloudError> {
        let path = self.path(dir);
        let entries = match fs::read_dir(&path) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(CloudError::Io { path, source }),
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| CloudError::Io {
                path: path.clone(),
                source,
            })?;
            if let Some(name) = entry.file_name().to_str() {
                names.push(name.to_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    fn read(&self, path: &str) -> Result<Option<Vec<u8>>, CloudError> {
        let path = self.path(path);
        match fs::read(&path) {
            Ok(data) => Ok(Some(data)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(CloudError::Io { path, source }),
        }
    }

    /// Writes through a temp file and a rename, so a sync client never uploads a partial
    /// file.
    fn write(&self, path: &str, data: &[u8]) -> Result<(), CloudError> {
        let path = self.path(path);
        let io = |source| CloudError::Io {
            path: path.clone(),
            source,
        };
        let dir = path.parent().unwrap_or(&self.root);
        fs::create_dir_all(dir).map_err(io)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
        temp.write_all(data).map_err(io)?;
        temp.persist(&path).map_err(|e| io(e.error))?;
        Ok(())
    }

    fn delete(&self, path: &str) -> Result<(), CloudError> {
        let path = self.path(path);
        match fs::remove_file(&path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                Err(CloudError::Io { path, source: err })
            }
            _ => Ok(()),
        }
    }

    fn describe(&self) -> String {
        self.root.display().to_string()
    }
}

/// Stores files on an rclone remote by running the `rclone` program.
#[derive(Debug)]
pub struct RcloneStore {
    rclone: PathBuf,
    /// `remote:folder`, or a plain local path.
    root: String,
    /// The last `NOTICE` line rclone printed.
    notice: Mutex<Option<String>>,
    canceled: AtomicBool,
}

/// rclone exit codes for a missing folder and a missing file.
const RCLONE_DIR_NOT_FOUND: i32 = 3;
const RCLONE_FILE_NOT_FOUND: i32 = 4;

impl RcloneStore {
    /// Builds a store for `folder` on `remote` (a remote name such as `gdrive`, with or
    /// without the trailing `:`).
    pub fn new(rclone: impl Into<PathBuf>, remote: &str, folder: &str) -> Self {
        let remote = remote.trim().trim_end_matches(':');
        let folder = folder.trim().trim_matches('/');
        Self {
            rclone: rclone.into(),
            root: format!("{remote}:{folder}"),
            notice: Mutex::new(None),
            canceled: AtomicBool::new(false),
        }
    }

    /// Builds a store for a plain local path; rclone treats it as a local folder.
    pub fn local(rclone: impl Into<PathBuf>, root: &Path) -> Self {
        Self {
            rclone: rclone.into(),
            root: root.display().to_string(),
            notice: Mutex::new(None),
            canceled: AtomicBool::new(false),
        }
    }

    fn remote_path(&self, path: &str) -> String {
        let path = path.trim_matches('/');
        if path.is_empty() {
            self.root.clone()
        } else if self.root.ends_with(':') || self.root.ends_with('/') {
            format!("{}{path}", self.root)
        } else {
            format!("{}/{path}", self.root)
        }
    }

    /// Runs rclone with `args` and returns its output. Kills rclone and returns
    /// [`CloudError::Canceled`] when the store is canceled while it runs.
    fn run(&self, args: &[&str]) -> Result<Output, CloudError> {
        if self.canceled.load(Ordering::SeqCst) {
            return Err(CloudError::Canceled);
        }
        let mut command = Command::new(&self.rclone);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hide_console(&mut command);
        let start_error = |source| CloudError::RcloneStart {
            rclone: self.rclone.clone(),
            source,
        };
        let mut child = command.spawn().map_err(start_error)?;
        // Read both pipes on their own threads: rclone blocks when a full pipe is not read.
        let stdout = child.stdout.take().map(read_all);
        let stderr = child.stderr.take().map(read_all);
        let status = loop {
            if let Some(status) = child.try_wait().map_err(start_error)? {
                break status;
            }
            if self.canceled.load(Ordering::SeqCst) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CloudError::Canceled);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let joined = |pipe: Option<std::thread::JoinHandle<Vec<u8>>>| {
            pipe.and_then(|p| p.join().ok()).unwrap_or_default()
        };
        let output = Output {
            status,
            stdout: joined(stdout),
            stderr: joined(stderr),
        };
        // rclone also prints NOTICE lines for failures; keep only those of successful runs.
        if output.status.success()
            && let Some(notice) = last_notice(&String::from_utf8_lossy(&output.stderr))
        {
            *self.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(notice);
        }
        Ok(output)
    }

    pub(crate) fn failed(args: &[&str], output: &Output) -> CloudError {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .map(strip_log_prefix)
            .unwrap_or("no output");
        CloudError::Rclone {
            command: args.first().copied().unwrap_or_default().to_owned(),
            message: match sign_in_hint(message) {
                Some(hint) => format!("{hint} ({message})"),
                None => message.to_owned(),
            },
        }
    }
}

/// Reads `pipe` to the end on a new thread.
fn read_all(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut data = Vec::new();
        let _ = pipe.read_to_end(&mut data);
        data
    })
}

/// Returns an rclone log line without its time stamp and level, such as
/// `2026/10/31 14:14:59 CRITICAL: `.
fn strip_log_prefix(line: &str) -> &str {
    let line = line.trim();
    let b = line.as_bytes();
    // `YYYY/MM/DD HH:MM:SS LEVEL: `; rclone pads some levels (`ERROR : `).
    if b.len() > 20
        && b[4] == b'/'
        && b[7] == b'/'
        && b[13] == b':'
        && b[19] == b' '
        && let Some(i) = line[20..].find(": ")
    {
        return line[20 + i + 2..].trim();
    }
    line
}

/// Advice for an rclone error caused by the remote's sign-in.
pub(crate) const SIGN_IN_ADVICE: &str =
    "Sign-in expired. Sign in again in Settings → Save sync → Account.";

/// Returns the sign-in advice when `message` holds it, else `message`.
pub fn brief(message: &str) -> &str {
    if message.contains(SIGN_IN_ADVICE) {
        SIGN_IN_ADVICE
    } else {
        message
    }
}

/// Returns advice for an rclone error caused by the remote's sign-in.
fn sign_in_hint(message: &str) -> Option<&'static str> {
    (message.contains("unauthorized_client") || message.contains("invalid_grant"))
        .then_some(SIGN_IN_ADVICE)
}

fn is_missing(output: &Output) -> bool {
    matches!(
        output.status.code(),
        Some(RCLONE_DIR_NOT_FOUND | RCLONE_FILE_NOT_FOUND)
    )
}

impl Store for RcloneStore {
    fn list(&self, dir: &str) -> Result<Vec<String>, CloudError> {
        #[derive(serde::Deserialize)]
        struct Item {
            #[serde(rename = "Name")]
            name: String,
        }
        let path = self.remote_path(dir);
        let args = ["lsjson", path.as_str()];
        let output = self.run(&args)?;
        if is_missing(&output) {
            return Ok(Vec::new());
        }
        if !output.status.success() {
            return Err(Self::failed(&args, &output));
        }
        let items: Vec<Item> = serde_json::from_slice(&output.stdout)
            .map_err(|e| CloudError::RcloneOutput(e.to_string()))?;
        let mut names: Vec<String> = items.into_iter().map(|i| i.name).collect();
        names.sort();
        Ok(names)
    }

    fn read(&self, path: &str) -> Result<Option<Vec<u8>>, CloudError> {
        let path = self.remote_path(path);
        let args = ["cat", path.as_str()];
        let output = self.run(&args)?;
        if is_missing(&output) {
            return Ok(None);
        }
        if !output.status.success() {
            return Err(Self::failed(&args, &output));
        }
        Ok(Some(output.stdout))
    }

    fn write(&self, path: &str, data: &[u8]) -> Result<(), CloudError> {
        let mut temp = tempfile::NamedTempFile::new().map_err(|source| CloudError::Io {
            path: std::env::temp_dir(),
            source,
        })?;
        temp.write_all(data).map_err(|source| CloudError::Io {
            path: temp.path().to_path_buf(),
            source,
        })?;
        let local = temp.path().display().to_string();
        let remote = self.remote_path(path);
        let args = ["copyto", local.as_str(), remote.as_str()];
        let output = self.run(&args)?;
        if !output.status.success() {
            return Err(Self::failed(&args, &output));
        }
        Ok(())
    }

    fn delete(&self, path: &str) -> Result<(), CloudError> {
        let path = self.remote_path(path);
        let args = ["deletefile", path.as_str()];
        let output = self.run(&args)?;
        if !output.status.success() && !is_missing(&output) {
            return Err(Self::failed(&args, &output));
        }
        Ok(())
    }

    fn describe(&self) -> String {
        self.root.clone()
    }

    fn set_canceled(&self, canceled: bool) {
        self.canceled.store(canceled, Ordering::SeqCst);
    }

    fn notice(&self) -> Option<String> {
        self.notice
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Returns the text of the last `NOTICE` line in rclone's `stderr`, without the time
/// stamp and level.
fn last_notice(stderr: &str) -> Option<String> {
    stderr
        .lines()
        .rev()
        .find_map(|line| line.split_once(" NOTICE: "))
        .map(|(_, text)| text.trim().to_owned())
}

/// Stops a console window from opening for rclone when the GUI runs it.
#[cfg(windows)]
fn hide_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_command: &mut Command) {}

/// File name of the rclone program on this platform.
#[cfg(windows)]
pub const RCLONE_EXE: &str = "rclone.exe";
#[cfg(not(windows))]
pub const RCLONE_EXE: &str = "rclone";

/// Returns the rclone program: `setting` when set, else the first `rclone` on `PATH`,
/// else the copy [`crate::setup::install_rclone`] installed.
pub fn find_rclone(setting: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = setting {
        return Some(path.to_path_buf());
    }
    let on_path = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(RCLONE_EXE))
            .find(|path| path.is_file())
    });
    on_path.or_else(|| {
        crate::setup::install_dir()
            .map(|dir| dir.join(RCLONE_EXE))
            .filter(|path| path.is_file())
    })
}

/// Remote types [`create_remote`] offers: rclone type and label.
pub const REMOTE_TYPES: [(&str, &str); 3] = [
    ("drive", "Google Drive"),
    ("dropbox", "Dropbox"),
    ("onedrive", "OneDrive"),
];

/// rclone's guide to creating a Google Drive client ID. rclone's shared client ID stops
/// working during 2026.
pub const DRIVE_CLIENT_ID_GUIDE: &str = "https://rclone.org/drive/#making-your-own-client-id";

/// Creates rclone remote `name` of `kind` (such as `drive`) with `options` (key and value,
/// such as `client_id`; empty values are skipped). rclone opens a browser for the sign-in
/// and returns when it is done. Refuses a name rclone already has, except a remote of the
/// same `kind` with no sign-in, which it replaces. Blocks up to [`SIGN_IN_TIMEOUT`].
///
/// `rclone config create` writes the remote before the sign-in, so a failed sign-in
/// deletes the remote again.
pub fn create_remote(
    rclone: &Path,
    name: &str,
    kind: &str,
    options: &[(&str, &str)],
) -> Result<(), CloudError> {
    match remote_info(rclone, name)? {
        Some(info) if info.signed_in || info.kind != kind => {
            return Err(CloudError::RemoteExists(name.to_owned()));
        }
        Some(_) => delete_remote(rclone, name)?,
        None => {}
    }
    let mut args = vec![
        "config".to_owned(),
        "create".into(),
        name.into(),
        kind.into(),
    ];
    args.extend(option_args(options));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = run_sign_in(rclone, &args).and_then(|output| {
        if output.status.success() {
            Ok(())
        } else {
            Err(RcloneStore::failed(&["config"], &output))
        }
    });
    if result.is_err() {
        let _ = delete_remote(rclone, name);
    }
    result
}

/// Deletes rclone remote `name` from rclone's config file.
fn delete_remote(rclone: &Path, name: &str) -> Result<(), CloudError> {
    let args = ["config", "delete", name];
    let output = run_rclone(rclone, &args)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(RcloneStore::failed(&args, &output))
    }
}

/// Signs in to Google Drive with `client_id` and `client_secret` in the browser, then
/// stores them and the new token on Drive remote `name`. Leaves the remote unchanged when
/// the sign-in fails: `rclone config update` alone writes the client ID before its
/// sign-in and keeps the old token when the sign-in fails. Blocks up to
/// [`SIGN_IN_TIMEOUT`].
pub fn set_drive_client(
    rclone: &Path,
    name: &str,
    client_id: &str,
    client_secret: &str,
) -> Result<(), CloudError> {
    let (client_id, client_secret) = (client_id.trim(), client_secret.trim());
    let args = ["authorize", "drive", client_id, client_secret];
    let output = run_sign_in(rclone, &args)?;
    if !output.status.success() {
        return Err(RcloneStore::failed(&args, &output));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let token = authorized_token(&stdout)
        .ok_or_else(|| CloudError::RcloneOutput("no token from rclone authorize".into()))?;
    let client_id = format!("client_id={client_id}");
    let client_secret = format!("client_secret={client_secret}");
    let token = format!("token={token}");
    let args = [
        "config",
        "update",
        name,
        &client_id,
        &client_secret,
        &token,
        "config_refresh_token=false",
    ];
    let output = run_rclone(rclone, &args)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(RcloneStore::failed(&["config"], &output))
    }
}

/// Signs in to remote `name` again in the browser (`rclone config reconnect`), keeping its
/// client ID. Blocks up to [`SIGN_IN_TIMEOUT`].
pub fn reconnect_remote(rclone: &Path, name: &str) -> Result<(), CloudError> {
    let remote = format!("{}:", name.trim().trim_end_matches(':'));
    let args = ["config", "reconnect", remote.as_str(), "--auto-confirm"];
    let output = run_sign_in(rclone, &args)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(RcloneStore::failed(&["config"], &output))
    }
}

/// Returns the token `rclone authorize` prints between its paste markers.
fn authorized_token(stdout: &str) -> Option<&str> {
    let start = stdout.find("--->")? + "--->".len();
    let end = stdout[start..].find("<---End paste")? + start;
    let token = stdout[start..end].trim();
    token.starts_with('{').then_some(token)
}

/// Runs an rclone command that waits for a browser sign-in. Stops rclone after
/// [`SIGN_IN_TIMEOUT`].
fn run_sign_in(rclone: &Path, args: &[&str]) -> Result<Output, CloudError> {
    let mut command = Command::new(rclone);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_console(&mut command);
    let start_error = |source| CloudError::RcloneStart {
        rclone: rclone.to_path_buf(),
        source,
    };
    let mut child = command.spawn().map_err(start_error)?;
    let started = std::time::Instant::now();
    loop {
        if child.try_wait().map_err(start_error)?.is_some() {
            return child.wait_with_output().map_err(start_error);
        }
        if started.elapsed() >= SIGN_IN_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CloudError::SignInTimeout);
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// An rclone remote's type and Google client ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteInfo {
    /// The rclone backend, such as `drive`.
    pub kind: String,
    /// The remote's own client ID; `None` means rclone's shared one.
    pub client_id: Option<String>,
    /// The remote has a sign-in token.
    pub signed_in: bool,
}

/// Returns the type and client ID of rclone remote `name`, or `None` when rclone has no
/// remote of that name. Reads rclone's config file only. Keeps no other value: the output
/// also holds the sign-in token.
pub fn remote_info(rclone: &Path, name: &str) -> Result<Option<RemoteInfo>, CloudError> {
    let name = name.trim().trim_end_matches(':');
    let args = ["config", "show", name];
    let output = run_rclone(rclone, &args)?;
    if !output.status.success() {
        return Err(RcloneStore::failed(&args, &output));
    }
    Ok(parse_remote_info(&String::from_utf8_lossy(&output.stdout)))
}

/// Reads `type` and `client_id` from the output of `rclone config show <name>`.
fn parse_remote_info(text: &str) -> Option<RemoteInfo> {
    let value = |key: &str| {
        text.lines().find_map(|line| {
            let (k, v) = line.split_once('=')?;
            let v = v.trim();
            (k.trim() == key && !v.is_empty()).then(|| v.to_owned())
        })
    };
    Some(RemoteInfo {
        kind: value("type")?,
        client_id: value("client_id"),
        signed_in: value("token").is_some(),
    })
}

fn option_args(options: &[(&str, &str)]) -> impl Iterator<Item = String> {
    options
        .iter()
        .filter(|(_, value)| !value.trim().is_empty())
        .map(|(key, value)| format!("{key}={}", value.trim()))
}

/// Runs rclone with no input, so a question from rclone fails instead of waiting.
pub(crate) fn run_rclone(rclone: &Path, args: &[&str]) -> Result<Output, CloudError> {
    let mut command = Command::new(rclone);
    command.args(args).stdin(Stdio::null());
    hide_console(&mut command);
    command.output().map_err(|source| CloudError::RcloneStart {
        rclone: rclone.to_path_buf(),
        source,
    })
}

/// Returns the version rclone reports, such as `v1.75.2`.
pub fn rclone_version(rclone: &Path) -> Result<String, CloudError> {
    let output = run_rclone(rclone, &["version"])?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("rclone "))
        .map(|v| v.trim().to_owned())
        .ok_or_else(|| CloudError::RcloneOutput(stdout.into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exercise(store: &dyn Store) {
        assert_eq!(store.list("").unwrap(), Vec::<String>::new());
        assert_eq!(store.list("games/missing").unwrap(), Vec::<String>::new());
        assert_eq!(store.read("games/a/state.json").unwrap(), None);

        store.write("games/a/state.json", b"one").unwrap();
        store.write("games/a/revs/1.zip", b"zip").unwrap();
        store.write("games/b/game.json", b"{}").unwrap();
        assert_eq!(
            store.read("games/a/state.json").unwrap().as_deref(),
            Some(&b"one"[..])
        );
        store.write("games/a/state.json", b"two").unwrap();
        assert_eq!(
            store.read("games/a/state.json").unwrap().as_deref(),
            Some(&b"two"[..])
        );
        assert_eq!(store.list("games").unwrap(), ["a", "b"]);
        assert_eq!(store.list("games/a").unwrap(), ["revs", "state.json"]);

        store.delete("games/a/revs/1.zip").unwrap();
        assert_eq!(store.read("games/a/revs/1.zip").unwrap(), None);
        store.delete("games/a/revs/1.zip").unwrap();
    }

    #[test]
    fn folder_store_reads_writes_lists_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        exercise(&FolderStore::new(dir.path().join("SteamShelve")));
    }

    /// Needs `rclone` on `PATH`; uses a local folder as the remote.
    #[test]
    #[ignore]
    fn rclone_store_reads_writes_lists_and_deletes() {
        let rclone = find_rclone(None).expect("rclone on PATH");
        assert!(rclone_version(&rclone).unwrap().starts_with('v'));
        let dir = tempfile::tempdir().unwrap();
        exercise(&RcloneStore::local(rclone, &dir.path().join("SteamShelve")));
    }

    #[test]
    fn rclone_notices_drop_the_time_stamp() {
        let stderr = "2026/10/31 12:30:11 NOTICE: gdrive: Use your own client_id.\n\
                      2026/10/31 12:30:12 ERROR : other\n";
        assert_eq!(
            last_notice(stderr).as_deref(),
            Some("gdrive: Use your own client_id.")
        );
        assert_eq!(last_notice("2026/10/31 12:30:12 ERROR : other"), None);
    }

    #[test]
    fn authorize_output_gives_the_token() {
        let stdout = "Waiting for code...\nGot code\nPaste the following into your remote \
                      machine --->\n{\"access_token\":\"a\",\"expiry\":\"x\"}\n<---End paste\n";
        assert_eq!(
            authorized_token(stdout),
            Some("{\"access_token\":\"a\",\"expiry\":\"x\"}")
        );
        assert_eq!(authorized_token("Waiting for code..."), None);
    }

    #[test]
    fn rclone_log_prefixes_are_removed() {
        assert_eq!(
            strip_log_prefix("2026/10/31 14:14:59 CRITICAL: Failed to create file system"),
            "Failed to create file system"
        );
        assert_eq!(
            strip_log_prefix("2026/10/31 14:14:59 ERROR : x: not found"),
            "x: not found"
        );
        assert_eq!(strip_log_prefix(" plain message "), "plain message");
    }

    #[test]
    fn sign_in_errors_get_advice() {
        assert!(sign_in_hint("couldn't fetch token: unauthorized_client: x").is_some());
        assert!(sign_in_hint("oauth2: \"invalid_grant\" \"Token has been expired\"").is_some());
        assert_eq!(sign_in_hint("directory not found"), None);
    }

    #[test]
    fn remote_info_reads_type_and_client_id() {
        let own = "[gdrive]\ntype = drive\nclient_id = 123.apps.googleusercontent.com\n\
                   client_secret = x\ntoken = {}\n";
        assert_eq!(
            parse_remote_info(own),
            Some(RemoteInfo {
                kind: "drive".into(),
                client_id: Some("123.apps.googleusercontent.com".into()),
                signed_in: true,
            })
        );
        let unfinished = "[gdrive]
type = drive
client_id = 123
client_secret = x
";
        assert!(!parse_remote_info(unfinished).unwrap().signed_in);
        let shared = "[gdrive]\ntype = drive\nclient_id = \ntoken = {}\n";
        assert_eq!(parse_remote_info(shared).unwrap().client_id, None);
        let missing = "[x]\n# couldn't find type of fs for \"x\"\n";
        assert_eq!(parse_remote_info(missing), None);
        let options = [("client_id", " id "), ("client_secret", "")];
        assert_eq!(option_args(&options).collect::<Vec<_>>(), ["client_id=id"]);
    }

    #[test]
    fn rclone_paths_join_remote_and_folder() {
        let store = RcloneStore::new("rclone", "gdrive:", "/SteamShelve/");
        assert_eq!(store.remote_path(""), "gdrive:SteamShelve");
        assert_eq!(
            store.remote_path("games/a/state.json"),
            "gdrive:SteamShelve/games/a/state.json"
        );
        let root = RcloneStore::new("rclone", "gdrive", "");
        assert_eq!(root.remote_path("games"), "gdrive:games");
    }

    #[test]
    fn brief_keeps_only_the_sign_in_advice() {
        let long = format!("rclone cat failed: {SIGN_IN_ADVICE} (couldn't fetch token)");
        assert_eq!(brief(&long), SIGN_IN_ADVICE);
        assert_eq!(
            brief("rclone cat failed: timeout"),
            "rclone cat failed: timeout"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_canceled_store_stops_rclone() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("rclone");
        fs::write(&script, "#!/bin/sh\nsleep 10\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let store = RcloneStore::new(&script, "remote", "folder");
        let started = std::time::Instant::now();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(200));
                store.set_canceled(true);
            });
            assert!(matches!(store.read("a"), Err(CloudError::Canceled)));
        });
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(matches!(store.read("a"), Err(CloudError::Canceled)));
        store.set_canceled(false);
    }
}
