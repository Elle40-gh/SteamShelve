//! Save sync setup: the step states of the Settings window, the cloud folder test, and
//! the rclone install from rclone.org.

use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::cloud::{self, CloudError, RemoteInfo, Store, StoreKind};

/// The setup steps in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Step {
    Storage,
    Rclone,
    Account,
    Folder,
    Device,
}

impl Step {
    pub fn label(self) -> &'static str {
        match self {
            Self::Storage => "Storage",
            Self::Rclone => "rclone",
            Self::Account => "Account",
            Self::Folder => "Folder",
            Self::Device => "Device",
        }
    }
}

/// The state of one step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// An earlier step is not done.
    Locked,
    /// The step needs input.
    Open,
    Done,
    /// The step works but needs a change soon. Later steps are unlocked.
    Warning(String),
    /// The step's test runs. Later steps are unlocked.
    Checking,
    Failed(Problem),
}

impl State {
    /// Returns whether later steps are unlocked.
    pub fn passed(&self) -> bool {
        matches!(self, Self::Done | Self::Warning(_) | Self::Checking)
    }
}

/// A failed check: the step to fix, a short cause and fix, and rclone's message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub step: Step,
    pub cause: String,
    pub fix: String,
    pub detail: String,
}

/// An rclone remote: its name and backend type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    pub kind: String,
}

/// The result of the cloud folder test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Test {
    Running,
    Passed,
    Failed(Problem),
}

/// The rclone program and its version, or why it cannot run.
pub type Found = Result<(PathBuf, String), String>;

/// What the Settings window found. `None` fields were not checked.
#[derive(Debug, Clone, Default)]
pub struct Findings {
    pub store: Option<StoreKind>,
    pub rclone: Option<Found>,
    pub remotes: Option<Result<Vec<Remote>, String>>,
    /// The chosen remote name; empty when none is chosen.
    pub remote: String,
    /// The chosen remote's type and client ID.
    pub remote_info: Option<RemoteInfo>,
    /// The local folder of the folder store; empty when none is set.
    pub folder: String,
    /// The test of the current store and cloud folder.
    pub test: Option<Test>,
}

/// Returns the state of each step that applies to the chosen store, in order.
pub fn steps(f: &Findings) -> Vec<(Step, State)> {
    let Some(store) = f.store else {
        return vec![(Step::Storage, State::Open)];
    };
    let mut out = vec![(Step::Storage, State::Done)];
    if store == StoreKind::Rclone {
        out.push((
            Step::Rclone,
            match &f.rclone {
                Some(Ok(_)) => State::Done,
                _ => State::Open,
            },
        ));
        out.push((Step::Account, account_state(f)));
    } else if f.folder.trim().is_empty() {
        out.push((Step::Folder, State::Open));
        out.push((Step::Device, State::Locked));
        return lock_after_open(out);
    }
    let folder = match &f.test {
        Some(Test::Passed) => State::Done,
        Some(Test::Running) => State::Checking,
        Some(Test::Failed(p)) if p.step == Step::Folder => State::Failed(p.clone()),
        _ => State::Open,
    };
    if let Some(Test::Failed(p)) = &f.test
        && p.step == Step::Account
        && let Some(account) = out.iter_mut().find(|(s, _)| *s == Step::Account)
    {
        account.1 = State::Failed(p.clone());
    }
    out.push((Step::Folder, folder));
    out.push((Step::Device, State::Done));
    lock_after_open(out)
}

fn account_state(f: &Findings) -> State {
    let listed = match &f.remotes {
        Some(Ok(remotes)) => remotes.iter().any(|r| r.name == f.remote.trim()),
        _ => false,
    };
    if !listed {
        return State::Open;
    }
    match &f.remote_info {
        Some(info)
            if !info.signed_in && cloud::REMOTE_TYPES.iter().any(|(k, _)| *k == info.kind) =>
        {
            State::Open
        }
        Some(info) if info.kind == "drive" && info.client_id.is_none() => State::Warning(
            "Uses rclone's shared client ID, which stops working in 2026.".to_owned(),
        ),
        _ => State::Done,
    }
}

/// Marks every step after the first one that is not passed as locked.
fn lock_after_open(mut steps: Vec<(Step, State)>) -> Vec<(Step, State)> {
    if let Some(first) = steps.iter().position(|(_, s)| !s.passed()) {
        for (_, state) in &mut steps[first + 1..] {
            *state = State::Locked;
        }
    }
    steps
}

/// Name of the file the test writes in the cloud folder.
pub const TEST_FILE: &str = ".steamshelve-test";

/// Writes [`TEST_FILE`] to `store`, reads it back and deletes it.
pub fn test_store(store: &dyn Store) -> Result<(), Problem> {
    let data = format!("steamshelve test {}", jiff::Timestamp::now());
    let run = || -> Result<(), CloudError> {
        store.write(TEST_FILE, data.as_bytes())?;
        let read = store.read(TEST_FILE)?;
        store.delete(TEST_FILE)?;
        if read.as_deref() == Some(data.as_bytes()) {
            Ok(())
        } else {
            Err(CloudError::RcloneOutput(
                "the file read back differs".to_owned(),
            ))
        }
    };
    run().map_err(|e| problem(&e.to_string()))
}

/// Returns the step to fix and the advice for an error of the cloud folder test.
pub fn problem(message: &str) -> Problem {
    let (step, cause, fix) = if message.contains("unauthorized_client")
        || message.contains("invalid_grant")
        || message.contains("couldn't fetch token")
    {
        (Step::Account, "Sign-in expired.", "Sign in again.")
    } else if message.contains("empty token found") {
        (Step::Account, "Not signed in.", "Sign in again.")
    } else if message.contains("didn't find section in config file") {
        (
            Step::Account,
            "Account not found in rclone.",
            "Pick another account.",
        )
    } else if message.to_lowercase().contains("permission denied") {
        (Step::Folder, "No write access.", "Pick another folder.")
    } else if message.contains("cannot run rclone") {
        (
            Step::Rclone,
            "rclone does not start.",
            "Install it again or browse to it.",
        )
    } else {
        (
            Step::Folder,
            "Cannot reach the cloud folder.",
            "Check the connection and retry.",
        )
    };
    let advice = format!("{} (", cloud::SIGN_IN_ADVICE);
    let detail = match message.split_once(&advice) {
        Some((head, tail)) => format!("{head}{}", tail.strip_suffix(')').unwrap_or(tail)),
        None => message.to_owned(),
    };
    Problem {
        step,
        cause: cause.to_owned(),
        fix: fix.to_owned(),
        detail,
    }
}

/// What [`look_up`] found for the rclone setting `setting` and the remote `remote`.
#[derive(Debug, Clone)]
pub struct Lookup {
    pub setting: String,
    pub rclone: Found,
    /// `None` when rclone was not found.
    pub remotes: Option<Result<Vec<Remote>, String>>,
    pub remote: String,
    /// The type and client ID of `remote`; `None` when it is empty or not found.
    pub remote_info: Option<RemoteInfo>,
}

/// Finds rclone for the setting `setting` (empty: `PATH` or the installed copy), its
/// version, its remotes, and the type and client ID of `remote`. Runs rclone up to three
/// times; call it off the UI thread.
pub fn look_up(setting: &str, remote: &str) -> Lookup {
    let setting = setting.trim();
    let rclone = cloud::find_rclone((!setting.is_empty()).then(|| Path::new(setting)))
        .filter(|r| r.is_file())
        .ok_or_else(|| "rclone not found.".to_owned())
        .and_then(|r| {
            let version = cloud::rclone_version(&r).map_err(|e| e.to_string())?;
            Ok((r, version))
        });
    let path = rclone.as_ref().ok().map(|(p, _)| p.clone());
    let remote = remote.trim().to_owned();
    Lookup {
        setting: setting.to_owned(),
        remotes: path
            .as_deref()
            .map(|p| list_remotes(p).map_err(|e| e.to_string())),
        remote_info: path
            .as_deref()
            .filter(|_| !remote.is_empty())
            .and_then(|p| cloud::remote_info(p, &remote).ok().flatten()),
        rclone,
        remote,
    }
}

/// Runs `rclone listremotes --long` and returns the remotes.
pub fn list_remotes(rclone: &Path) -> Result<Vec<Remote>, CloudError> {
    let args = ["listremotes", "--long"];
    let output = cloud::run_rclone(rclone, &args)?;
    if !output.status.success() {
        return Err(cloud::RcloneStore::failed(&args, &output));
    }
    Ok(parse_remotes(&String::from_utf8_lossy(&output.stdout)))
}

/// Reads `name: type` lines; names can hold spaces but not `:`.
fn parse_remotes(text: &str) -> Vec<Remote> {
    text.lines()
        .filter_map(|line| {
            let (name, kind) = line.split_once(':')?;
            let (name, kind) = (name.trim(), kind.trim());
            (!name.is_empty()).then(|| Remote {
                name: name.to_owned(),
                kind: kind.to_owned(),
            })
        })
        .collect()
}

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("rclone.org has no rclone for this system ({os}, {arch})")]
    Unsupported { os: String, arch: String },
    #[error("download failed: {0}")]
    Download(String),
    #[error("the SHA-256 sum of {0} does not match")]
    Checksum(String),
    #[error("{0} is not in the published SHA-256 sums")]
    NoChecksum(String),
    #[error("the zip has no {0}")]
    MissingEntry(String),
    #[error("bad zip: {0}")]
    Zip(String),
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

const DOWNLOADS: &str = "https://downloads.rclone.org";

/// Returns rclone's names for `os` and `arch` (`std::env::consts` values), such as
/// `linux` and `amd64`.
fn platform(os: &str, arch: &str) -> Option<(&'static str, &'static str)> {
    let os = match os {
        "linux" => "linux",
        "windows" => "windows",
        _ => return None,
    };
    let arch = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        _ => return None,
    };
    Some((os, arch))
}

/// Returns the release zip name, such as `rclone-v1.76.0-linux-amd64.zip`.
fn asset_name(version: &str, os: &str, arch: &str) -> String {
    format!("rclone-{version}-{os}-{arch}.zip")
}

/// Returns the version in `version.txt`, such as `v1.76.0` from `rclone v1.76.0`.
fn parse_version(text: &str) -> Option<&str> {
    let version = text.trim().strip_prefix("rclone ")?.trim();
    (version.starts_with('v') && !version.contains(['/', ' '])).then_some(version)
}

/// Returns the sum for `asset` from a `SHA256SUMS` file (`<hex>  <name>` lines inside a
/// PGP clear-signed message).
fn parse_sum<'a>(text: &'a str, asset: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let (sum, name) = line.split_once("  ")?;
        (name.trim() == asset && sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit()))
            .then_some(sum)
    })
}

/// Returns the folder [`install_rclone`] installs to: `steamshelve/rclone` in the local
/// data folder, which Windows does not copy between computers.
pub fn install_dir() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join("steamshelve").join("rclone"))
}

/// Downloads the current rclone for this system from rclone.org, checks the zip against
/// the published SHA-256 sums, and puts the program in `dir` (normally [`install_dir`]).
/// Replaces an earlier copy there. Returns the program path and version. Blocks for the
/// download.
pub fn install_rclone(dir: &Path) -> Result<(PathBuf, String), InstallError> {
    let (os, arch) = platform(std::env::consts::OS, std::env::consts::ARCH).ok_or_else(|| {
        InstallError::Unsupported {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
        }
    })?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(300)))
        .user_agent(crate::user_agent())
        .build()
        .into();
    let get = |url: &str, limit: u64| -> Result<Vec<u8>, InstallError> {
        agent
            .get(url)
            .call()
            .and_then(|mut r| r.body_mut().with_config().limit(limit).read_to_vec())
            .map_err(|e| InstallError::Download(format!("{url}: {e}")))
    };
    let version_text =
        String::from_utf8_lossy(&get(&format!("{DOWNLOADS}/version.txt"), 1024)?).into_owned();
    let version = parse_version(&version_text)
        .ok_or_else(|| InstallError::Download(format!("unexpected version.txt: {version_text}")))?
        .to_owned();
    let asset = asset_name(&version, os, arch);
    let sums = get(&format!("{DOWNLOADS}/{version}/SHA256SUMS"), 1 << 20)?;
    let sums = String::from_utf8_lossy(&sums);
    let sum = parse_sum(&sums, &asset).ok_or_else(|| InstallError::NoChecksum(asset.clone()))?;
    let zip = get(&format!("{DOWNLOADS}/{version}/{asset}"), 256 << 20)?;
    let entry = format!("{}/{}", asset.trim_end_matches(".zip"), cloud::RCLONE_EXE);
    let path = install_zip(&zip, sum, &asset, &entry, dir)?;
    Ok((path, version))
}

/// Checks `zip` against `sum`, then writes its file `entry` to `dir` as
/// [`cloud::RCLONE_EXE`] through a temp file and a rename. Returns the program path.
fn install_zip(
    zip: &[u8],
    sum: &str,
    asset: &str,
    entry: &str,
    dir: &Path,
) -> Result<PathBuf, InstallError> {
    let actual = Sha256::digest(zip);
    let actual: String = actual.iter().map(|b| format!("{b:02x}")).collect();
    if !actual.eq_ignore_ascii_case(sum) {
        return Err(InstallError::Checksum(asset.to_owned()));
    }
    let mut archive =
        zip::ZipArchive::new(Cursor::new(zip)).map_err(|e| InstallError::Zip(e.to_string()))?;
    let mut file = archive
        .by_name(entry)
        .map_err(|_| InstallError::MissingEntry(entry.to_owned()))?;
    let mut data = Vec::new();
    file.read_to_end(&mut data)
        .map_err(|e| InstallError::Zip(e.to_string()))?;
    let io = |path: &Path| {
        let path = path.to_path_buf();
        move |source| InstallError::Io { path, source }
    };
    fs::create_dir_all(dir).map_err(io(dir))?;
    let target = dir.join(cloud::RCLONE_EXE);
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(io(dir))?;
    std::io::Write::write_all(&mut temp, &data).map_err(io(temp.path()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o755))
            .map_err(io(temp.path()))?;
    }
    temp.persist(&target).map_err(|e| InstallError::Io {
        path: target.clone(),
        source: e.error,
    })?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(name: &str, kind: &str) -> Remote {
        Remote {
            name: name.into(),
            kind: kind.into(),
        }
    }

    fn rclone_ready() -> Findings {
        Findings {
            store: Some(StoreKind::Rclone),
            rclone: Some(Ok(("/usr/bin/rclone".into(), "v1.76.0".into()))),
            remotes: Some(Ok(vec![remote("gdrive", "drive")])),
            remote: "gdrive".into(),
            remote_info: Some(RemoteInfo {
                kind: "drive".into(),
                client_id: Some("id".into()),
                signed_in: true,
            }),
            ..Findings::default()
        }
    }

    fn states(f: &Findings) -> Vec<(Step, State)> {
        steps(f)
    }

    #[test]
    fn sync_off_shows_only_storage() {
        assert_eq!(states(&Findings::default()), [(Step::Storage, State::Open)]);
    }

    #[test]
    fn missing_rclone_locks_the_later_steps() {
        let f = Findings {
            rclone: Some(Err("rclone not found".into())),
            ..rclone_ready()
        };
        let s = states(&f);
        assert_eq!(s[1], (Step::Rclone, State::Open));
        assert!(s[2..].iter().all(|(_, st)| *st == State::Locked));
        assert_eq!(s.len(), 5);
    }

    #[test]
    fn unknown_remote_keeps_the_account_step_open() {
        let f = Findings {
            remote: "other".into(),
            ..rclone_ready()
        };
        assert_eq!(states(&f)[2], (Step::Account, State::Open));
    }

    #[test]
    fn shared_client_id_warns_and_unlocks_the_folder_step() {
        let mut f = rclone_ready();
        f.remote_info = Some(RemoteInfo {
            kind: "drive".into(),
            client_id: None,
            signed_in: true,
        });
        let s = states(&f);
        assert!(matches!(s[2].1, State::Warning(_)));
        assert_eq!(s[3], (Step::Folder, State::Open));
    }

    #[test]
    fn a_remote_without_a_token_points_at_the_account_step() {
        let message = "rclone copyto failed: drive: failed when making oauth client:                        failed to create oauth client: empty token found";
        let p = problem(message);
        assert_eq!(
            (p.step, p.cause.as_str()),
            (Step::Account, "Not signed in.")
        );
        assert_eq!(problem("timeout").cause, "Cannot reach the cloud folder.");
    }

    #[test]
    fn an_account_without_a_sign_in_keeps_the_account_step_open() {
        let mut f = rclone_ready();
        f.remote_info = Some(RemoteInfo {
            kind: "drive".into(),
            client_id: Some("id".into()),
            signed_in: false,
        });
        assert_eq!(states(&f)[2], (Step::Account, State::Open));
    }

    #[test]
    fn passed_test_completes_every_step() {
        let f = Findings {
            test: Some(Test::Passed),
            ..rclone_ready()
        };
        assert!(states(&f).iter().all(|(_, s)| *s == State::Done));
    }

    #[test]
    fn sign_in_failure_marks_the_account_step() {
        let f = Findings {
            test: Some(Test::Failed(problem(
                "rclone copyto failed: couldn't fetch token: unauthorized_client",
            ))),
            ..rclone_ready()
        };
        let s = states(&f);
        assert!(matches!(&s[2].1, State::Failed(p) if p.cause == "Sign-in expired."));
        assert_eq!(s[3], (Step::Folder, State::Locked));
    }

    #[test]
    fn folder_failure_marks_the_folder_step() {
        let f = Findings {
            test: Some(Test::Failed(problem(
                "rclone copyto failed: connection reset",
            ))),
            ..rclone_ready()
        };
        let s = states(&f);
        assert_eq!(s[2].1, State::Done);
        assert!(matches!(&s[3].1, State::Failed(p) if p.step == Step::Folder));
        assert_eq!(s[4], (Step::Device, State::Locked));
    }

    #[test]
    fn folder_store_skips_rclone_and_account() {
        let mut f = Findings {
            store: Some(StoreKind::Folder),
            ..Findings::default()
        };
        let names = |f: &Findings| states(f).iter().map(|(s, _)| *s).collect::<Vec<_>>();
        assert_eq!(names(&f), [Step::Storage, Step::Folder, Step::Device]);
        assert_eq!(states(&f)[2].1, State::Locked);
        f.folder = "/sync".into();
        f.test = Some(Test::Running);
        assert_eq!(states(&f)[1].1, State::Checking);
        assert_eq!(states(&f)[2].1, State::Done);
        f.test = Some(Test::Passed);
        assert!(states(&f).iter().all(|(_, s)| *s == State::Done));
    }

    #[test]
    fn test_store_writes_reads_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let store = cloud::FolderStore::new(dir.path().join("SteamShelve"));
        test_store(&store).unwrap();
        assert!(!dir.path().join("SteamShelve").join(TEST_FILE).exists());
    }

    #[test]
    fn remotes_parse_names_with_spaces() {
        let text = "gdrive:     drive\nmy box:     dropbox\n\n";
        assert_eq!(
            parse_remotes(text),
            [remote("gdrive", "drive"), remote("my box", "dropbox")]
        );
    }

    #[test]
    fn release_names_follow_rclone_org() {
        assert_eq!(platform("linux", "x86_64"), Some(("linux", "amd64")));
        assert_eq!(platform("windows", "aarch64"), Some(("windows", "arm64")));
        assert_eq!(platform("macos", "x86_64"), None);
        assert_eq!(
            asset_name("v1.76.0", "windows", "amd64"),
            "rclone-v1.76.0-windows-amd64.zip"
        );
        assert_eq!(parse_version("rclone v1.76.0\n"), Some("v1.76.0"));
        assert_eq!(parse_version("<html>"), None);
    }

    #[test]
    fn sums_come_from_the_signed_list() {
        let sum = "b00f00b3266c3764413afe599d3ec316f6f43b3e0ea8a0bc1d186d2133e46df7";
        let text = format!(
            "-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA1\n\n\
             {sum}  rclone-v1.76.0-linux-amd64.zip\n\
             9db7ee9b725bce7cdd195b9183449a4c6fb93cad3e6578e70b87c0bc7f6062e9  \
             rclone-v1.76.0-linux-amd64.deb\n-----BEGIN PGP SIGNATURE-----\n"
        );
        assert_eq!(
            parse_sum(&text, "rclone-v1.76.0-linux-amd64.zip"),
            Some(sum)
        );
        assert_eq!(parse_sum(&text, "rclone-v1.76.0-linux-arm64.zip"), None);
    }

    fn zip_with(entry: &str, data: &[u8]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file(entry, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut writer, data).unwrap();
        writer.finish().unwrap().into_inner()
    }

    fn sha(data: &[u8]) -> String {
        Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    #[test]
    fn install_checks_the_sum_and_replaces_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let entry = format!("rclone-v1-linux-amd64/{}", cloud::RCLONE_EXE);
        let zip = zip_with(&entry, b"new");
        let err = install_zip(&zip, &"0".repeat(64), "a.zip", &entry, dir.path()).unwrap_err();
        assert!(matches!(err, InstallError::Checksum(_)));
        assert!(!dir.path().join(cloud::RCLONE_EXE).exists());

        fs::write(dir.path().join(cloud::RCLONE_EXE), "old").unwrap();
        let path = install_zip(&zip, &sha(&zip), "a.zip", &entry, dir.path()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o111,
                0o111
            );
        }
        let err = install_zip(&zip, &sha(&zip), "a.zip", "other/rclone", dir.path()).unwrap_err();
        assert!(matches!(err, InstallError::MissingEntry(_)));
    }

    /// Writes a shell script that stands in for rclone.
    #[cfg(unix)]
    fn fake_rclone(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("rclone");
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn fake_rclone_lists_remotes_and_fails_the_test_on_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let rclone = fake_rclone(
            dir.path(),
            r#"case "$1" in
  listremotes) printf 'gdrive:  drive\nbox:     dropbox\n' ;;
  *) echo "2026/11/10 12:00:00 CRITICAL: couldn't fetch token: unauthorized_client" >&2; exit 1 ;;
esac"#,
        );
        assert_eq!(
            list_remotes(&rclone).unwrap(),
            [remote("gdrive", "drive"), remote("box", "dropbox")]
        );
        let store = cloud::RcloneStore::new(&rclone, "gdrive", "SteamShelve");
        let p = test_store(&store).unwrap_err();
        assert_eq!(
            (p.step, p.cause.as_str()),
            (Step::Account, "Sign-in expired.")
        );
        assert_eq!(
            p.detail,
            "rclone copyto failed: couldn't fetch token: unauthorized_client"
        );
    }

    /// Downloads rclone from rclone.org into a temp folder. Needs the network.
    #[test]
    #[ignore]
    fn install_downloads_a_working_rclone() {
        let dir = tempfile::tempdir().unwrap();
        let (path, version) = install_rclone(dir.path()).unwrap();
        assert_eq!(cloud::rclone_version(&path).unwrap(), version);
    }
}
