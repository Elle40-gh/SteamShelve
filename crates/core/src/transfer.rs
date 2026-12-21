//! Transfers the API key and one cloud account in a password-encrypted file.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use age::secrecy::SecretString;
use serde::{Deserialize, Serialize};

use crate::cloud::{self, StoreKind};
use crate::config::Settings;

const MAX_BYTES: u64 = 1024 * 1024;
const WORK_FACTOR: u8 = 17;

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error("Password must have at least 8 characters.")]
    Password,
    #[error("Cannot read or write the transfer file: {0}")]
    Io(#[from] std::io::Error),
    #[error("Cannot open the transfer. Check the password and file.")]
    Decrypt,
    #[error("Invalid setup transfer. Export it again with a compatible version.")]
    Format,
    #[error("Transfer file is too large. Choose a setup transfer file.")]
    Size,
    #[error("Cannot encrypt the transfer. Try exporting again.")]
    Encrypt,
    #[error("rclone is missing. Install it in Save sync before importing or exporting an account.")]
    NoRclone,
    #[error("Cannot read or create the cloud account. Check rclone and try again.")]
    Account,
    #[error("This account has unsupported options. Set it up on this device manually.")]
    UnsupportedAccount,
    #[error("Cloud folder cannot be transferred. Use a relative path with / under Save sync.")]
    CloudFolder,
}

/// Holds portable settings. Contains account credentials; do not log it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    version: u32,
    api_key: Option<String>,
    store: Option<String>,
    cloud_folder: Option<String>,
    account: Option<Account>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Account {
    name: String,
    options: BTreeMap<String, String>,
}

impl Package {
    pub fn has_api_key(&self) -> bool {
        self.api_key.is_some()
    }

    pub fn account_kind(&self) -> Option<&str> {
        self.account
            .as_ref()?
            .options
            .get("type")
            .map(String::as_str)
    }

    pub fn cloud_folder(&self) -> Option<&str> {
        self.cloud_folder.as_deref()
    }

    pub fn needs_rclone(&self) -> bool {
        self.account.is_some()
    }

    pub fn uses_local_folder(&self) -> bool {
        self.store.as_deref() == Some("folder")
    }

    pub fn account_name(&self) -> Option<&str> {
        self.account.as_ref().map(|a| a.name.as_str())
    }

    fn validate(&self) -> Result<(), Error> {
        if self.version != 1
            || self
                .store
                .as_deref()
                .is_some_and(|s| StoreKind::parse(s).is_none())
            || (self.store.as_deref() == Some("rclone")) != self.account.is_some()
        {
            return Err(Error::Format);
        }
        if let Some(account) = &self.account {
            validate_account(account)?;
        }
        if !self.cloud_folder.as_deref().is_none_or(portable_folder) {
            return Err(Error::Format);
        }
        Ok(())
    }
}

/// Returns whether `folder` is a relative `/`-separated path that stays inside the store.
fn portable_folder(folder: &str) -> bool {
    !(folder.contains([':', '\\'])
        || folder.chars().any(char::is_control)
        || folder.starts_with('/')
        || folder.split('/').any(|p| p == ".."))
}

/// Collects stored settings and only the selected account. Ignores environment API keys.
pub fn collect(settings: &Settings) -> Result<Package, Error> {
    if !settings
        .sync
        .cloud_folder
        .as_deref()
        .is_none_or(portable_folder)
    {
        return Err(Error::CloudFolder);
    }
    let account = if settings.sync.store == Some(StoreKind::Rclone) {
        let rclone = cloud::find_rclone(settings.sync.rclone.as_deref()).ok_or(Error::NoRclone)?;
        let name = settings.sync.remote.as_deref().ok_or(Error::Account)?;
        let name = name.trim().trim_end_matches(':');
        if !valid_name(name) {
            return Err(Error::UnsupportedAccount);
        }
        let output =
            cloud::run_rclone(&rclone, &["config", "show", name]).map_err(|_| Error::Account)?;
        if !output.status.success() {
            return Err(Error::Account);
        }
        Some(parse_account(
            name,
            &String::from_utf8_lossy(&output.stdout),
        )?)
    } else {
        None
    };
    let package = Package {
        version: 1,
        api_key: settings.api_key.clone(),
        store: settings.sync.store.map(|s| s.as_str().to_owned()),
        cloud_folder: settings.sync.cloud_folder.clone(),
        account,
    };
    package.validate()?;
    Ok(package)
}

fn parse_account(name: &str, text: &str) -> Result<Account, Error> {
    let mut options = BTreeMap::new();
    let mut section = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            if section || line != format!("[{name}]") {
                return Err(Error::Account);
            }
            section = true;
        } else if !line.is_empty() && !line.starts_with(['#', ';']) {
            let (key, value) = line.split_once('=').ok_or(Error::Account)?;
            if !section
                || options
                    .insert(key.trim().into(), value.trim().into())
                    .is_some()
            {
                return Err(Error::Account);
            }
        }
    }
    let account = Account {
        name: name.into(),
        options,
    };
    validate_account(&account)?;
    Ok(account)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_. ".contains(c))
}

fn validate_account(account: &Account) -> Result<(), Error> {
    let kind = account.options.get("type").ok_or(Error::Account)?;
    let allowed: &[&str] = match kind.as_str() {
        "drive" => &["scope", "root_folder_id", "team_drive", "shared_with_me"],
        "onedrive" => &["drive_id", "drive_type", "region", "tenant"],
        "dropbox" => &[],
        _ => return Err(Error::UnsupportedAccount),
    };
    if !valid_name(&account.name)
        || account.options.get("token").is_none_or(String::is_empty)
        || account.options.iter().any(|(k, v)| {
            v.contains(['\r', '\n', '\0'])
                || !(allowed.contains(&k.as_str())
                    || ["type", "token", "client_id", "client_secret"].contains(&k.as_str()))
        })
    {
        return Err(Error::UnsupportedAccount);
    }
    Ok(())
}

/// Writes an age-encrypted transfer through a temporary file and rename.
pub fn export(path: &Path, password: &str, settings: &Settings) -> Result<(), Error> {
    let encrypted = encrypt(&collect(settings)?, password)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(&encrypted)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| Error::Io(e.error))?;
    Ok(())
}

fn encrypt(package: &Package, password: &str) -> Result<Vec<u8>, Error> {
    if password.chars().count() < 8 {
        return Err(Error::Password);
    }
    let bytes = serde_json::to_vec(package).map_err(|_| Error::Format)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(Error::Size);
    }
    let mut recipient = age::scrypt::Recipient::new(SecretString::from(password.to_owned()));
    // Fix the work factor so exports stay within the import memory limit on every device.
    recipient.set_work_factor(WORK_FACTOR);
    age::encrypt(&recipient, &bytes).map_err(|_| Error::Encrypt)
}

/// Decrypts and validates a transfer without changing settings or cloud accounts.
pub fn read(path: &Path, password: &str) -> Result<Package, Error> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_BYTES + 4097)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES + 4096 {
        return Err(Error::Size);
    }
    decrypt(&bytes, password)
}

fn decrypt(bytes: &[u8], password: &str) -> Result<Package, Error> {
    let mut identity = age::scrypt::Identity::new(SecretString::from(password.to_owned()));
    identity.set_max_work_factor(WORK_FACTOR);
    let plaintext = age::decrypt(&identity, bytes).map_err(|_| Error::Decrypt)?;
    if plaintext.len() as u64 > MAX_BYTES {
        return Err(Error::Size);
    }
    let package: Package = serde_json::from_slice(&plaintext).map_err(|_| Error::Format)?;
    package.validate()?;
    Ok(package)
}

/// Creates a separate cloud account and fills portable settings. Keeps device fields.
/// The caller saves the returned settings after review. Created accounts stay on cancel.
pub fn apply(package: &Package, local: &Settings) -> Result<Settings, Error> {
    package.validate()?;
    let mut settings = local.clone();
    if let Some(account) = &package.account {
        let rclone = cloud::find_rclone(local.sync.rclone.as_deref()).ok_or(Error::NoRclone)?;
        let remotes = crate::setup::list_remotes(&rclone).map_err(|_| Error::Account)?;
        let mut name = account.name.clone();
        let mut suffix = 2;
        while remotes.iter().any(|r| r.name.eq_ignore_ascii_case(&name)) {
            name = format!("{}-{suffix}", account.name);
            suffix += 1;
        }
        let mut args = vec![
            "config".to_owned(),
            "create".into(),
            name.clone(),
            account.options["type"].clone(),
        ];
        args.extend(
            account
                .options
                .iter()
                .filter(|(k, _)| k.as_str() != "type")
                .map(|(k, v)| format!("{k}={v}")),
        );
        // Values came from rclone's stored config. Keep its obscured client secret intact.
        args.extend([
            "--no-obscure".into(),
            "--non-interactive".into(),
            "config_refresh_token=false".into(),
        ]);
        let refs: Vec<_> = args.iter().map(String::as_str).collect();
        let output = cloud::run_rclone(&rclone, &refs).map_err(|_| Error::Account)?;
        let stored = cloud::run_rclone(&rclone, &["config", "show", &name])
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| parse_account(&name, &String::from_utf8_lossy(&o.stdout)).ok());
        // rclone can return a wizard question after storing a complete account.
        // Verify the stored options before accepting the import.
        if !output.status.success() || stored.is_none_or(|stored| stored.options != account.options)
        {
            let _ = cloud::run_rclone(&rclone, &["config", "delete", &name]);
            return Err(Error::Account);
        }
        settings.sync.remote = Some(name);
    }
    if let Some(key) = &package.api_key {
        settings.api_key = Some(key.clone());
    }
    if let Some(store) = &package.store {
        settings.sync.store = StoreKind::parse(store);
        settings.sync.cloud_folder = package.cloud_folder.clone();
    }
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package() -> Package {
        Package {
            version: 1,
            api_key: Some("private-key".into()),
            store: Some("rclone".into()),
            cloud_folder: Some("SteamShelve".into()),
            account: Some(parse_account("drive", "[drive]\ntype = drive\nclient_id = own\nclient_secret = obscured\ntoken = {\"refresh_token\":\"private-token\"}\n").unwrap()),
        }
    }

    #[test]
    fn encrypted_transfer_rejects_wrong_password_and_tampering() {
        let bytes = encrypt(&package(), "eight words make a better password").unwrap();
        assert!(!bytes.windows(11).any(|w| w == b"private-key"));
        let restored = decrypt(&bytes, "eight words make a better password").unwrap();
        assert_eq!(restored.api_key.as_deref(), Some("private-key"));
        assert_eq!(
            restored.account.unwrap().options["client_secret"],
            "obscured"
        );
        assert!(matches!(
            decrypt(&bytes, "wrong password"),
            Err(Error::Decrypt)
        ));
        let mut changed = bytes;
        *changed.last_mut().unwrap() ^= 1;
        assert!(matches!(
            decrypt(&changed, "eight words make a better password"),
            Err(Error::Decrypt)
        ));
    }

    #[test]
    fn transfer_excludes_local_settings_and_keeps_destination_fields() {
        let local = Settings {
            api_key: Some("key".into()),
            steam_dir: Some("local-steam".into()),
            scan_folders: vec!["local-games".into()],
            sync: crate::config::SyncSettings {
                device: Some("local-device".into()),
                folder: Some("local-saves".into()),
                store: Some(StoreKind::Folder),
                ..Default::default()
            },
            ..Default::default()
        };
        let package = collect(&local).unwrap();
        let json = serde_json::to_string(&package).unwrap();
        for value in ["local-steam", "local-games", "local-device", "local-saves"] {
            assert!(!json.contains(value));
        }
        let mut target = local.clone();
        target.api_key = None;
        assert_eq!(apply(&package, &target).unwrap(), local);
    }

    #[test]
    fn rejects_nonportable_accounts_and_invalid_formats() {
        assert!(
            parse_account(
                "drive",
                "[drive]\ntype=drive\ntoken={}\nservice_account_file=/private/key.json"
            )
            .is_err()
        );
        assert!(
            parse_account(
                "drive",
                "[drive]\ntype=drive\ntoken={}\n[other]\ntype=dropbox"
            )
            .is_err()
        );
        let mut p = package();
        p.version = 2;
        assert!(matches!(p.validate(), Err(Error::Format)));
        p.version = 1;
        p.cloud_folder = Some("../saves".into());
        assert!(p.validate().is_err());
        assert!(matches!(encrypt(&package(), "short"), Err(Error::Password)));
        let settings = Settings {
            sync: crate::config::SyncSettings {
                store: Some(StoreKind::Folder),
                cloud_folder: Some("Games\\Saves".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(matches!(collect(&settings), Err(Error::CloudFolder)));
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "needs rclone on PATH; uses a temporary config"]
    fn rclone_setup_transfer_keeps_other_accounts_and_credentials() {
        use std::os::unix::fs::PermissionsExt;
        let rclone = cloud::find_rclone(None).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("rclone.conf");
        let original = "[drive]\ntype = drive\nclient_id = own\nclient_secret = obscured\ntoken = {\"access_token\":\"test\",\"refresh_token\":\"private-token\"}\n\n[unrelated]\ntype = dropbox\ntoken = private-other-account\n";
        fs::write(&config, original).unwrap();
        let script = dir.path().join("rclone");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nexec '{}' --config '{}' \"$@\"\n",
                rclone.display(),
                config.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let source = Settings {
            api_key: Some("private-key".into()),
            sync: crate::config::SyncSettings {
                store: Some(StoreKind::Rclone),
                rclone: Some(script.clone()),
                remote: Some("drive".into()),
                cloud_folder: Some("SteamShelve".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        let package = collect(&source).unwrap();
        assert!(
            !serde_json::to_string(&package)
                .unwrap()
                .contains("private-other-account")
        );
        let file = dir.path().join("setup.age");
        export(&file, "transfer password", &source).unwrap();
        let package = read(&file, "transfer password").unwrap();
        let target = apply(&package, &source).unwrap();
        assert_eq!(target.sync.remote.as_deref(), Some("drive-2"));
        let imported = collect(&target).unwrap().account.unwrap();
        assert_eq!(imported.options, package.account.unwrap().options);
        let stored = fs::read_to_string(config).unwrap();
        assert!(stored.contains("[unrelated]"));
        assert!(stored.contains("token = private-other-account"));
        assert!(stored.contains("[drive]"));
        assert!(stored.contains("[drive-2]"));
    }
}
