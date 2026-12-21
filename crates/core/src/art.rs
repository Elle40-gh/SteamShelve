//! Finds SteamGridDB art for a shortcut, downloads it to a staging folder, and moves it
//! into `userdata/<id>/config/grid/` under the app ID names Steam reads.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::names;

const API_BASE: &str = "https://www.steamgriddb.com/api/v2";
const MAX_IMAGE_BYTES: u64 = 50 * 1024 * 1024;
/// Extensions checked when deciding whether a grid slot already holds art.
const KNOWN_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "ico", "webp"];
/// Folder in `grid/` that holds the files [`replace`] took out of their slots.
pub const BACKUP_DIR: &str = "steamshelve-backup";
/// Backups kept per slot in [`BACKUP_DIR`].
const SLOT_BACKUPS: usize = 5;

/// Art slots, in [`ArtKind::ALL`] order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArtKind {
    /// 600×900 library capsule, `<appid>p`.
    Portrait,
    /// 920×430 capsule, `<appid>`.
    Wide,
    /// Banner, `<appid>_hero`.
    Hero,
    /// Transparent logo, `<appid>_logo`.
    Logo,
    /// Icon, `<appid>_icon`; the shortcut's `icon` field points to it.
    Icon,
}

impl ArtKind {
    pub const ALL: [ArtKind; 5] = [
        ArtKind::Portrait,
        ArtKind::Wide,
        ArtKind::Hero,
        ArtKind::Logo,
        ArtKind::Icon,
    ];

    /// Returns the position of the kind in [`ArtKind::ALL`].
    pub fn index(self) -> usize {
        self as usize
    }

    pub fn label(self) -> &'static str {
        match self {
            ArtKind::Portrait => "portrait",
            ArtKind::Wide => "wide",
            ArtKind::Hero => "hero",
            ArtKind::Logo => "logo",
            ArtKind::Icon => "icon",
        }
    }

    fn file_stem(self, app_id: u32) -> String {
        let suffix = match self {
            ArtKind::Portrait => "p",
            ArtKind::Wide => "",
            ArtKind::Hero => "_hero",
            ArtKind::Logo => "_logo",
            ArtKind::Icon => "_icon",
        };
        format!("{app_id}{suffix}")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ArtError {
    #[error("SteamGridDB rejected the API key")]
    Unauthorized,
    #[error("SteamGridDB request failed: {0}")]
    Http(String),
    #[error("SteamGridDB returned an unexpected response: {0}")]
    BadResponse(String),
}

impl From<ureq::Error> for ArtError {
    fn from(err: ureq::Error) -> Self {
        match err {
            ureq::Error::StatusCode(401 | 403) => ArtError::Unauthorized,
            other => ArtError::Http(other.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ArtGame {
    pub id: u64,
    pub name: String,
    /// Unix time in seconds.
    pub release_date: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ArtImage {
    pub url: String,
    /// A smaller preview of the image.
    pub thumb: Option<String>,
    pub mime: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// A SteamGridDB game and the image picked for each kind. Kinds without an image stay
/// empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtChoice {
    pub game: ArtGame,
    pub images: Vec<(ArtKind, ArtImage)>,
}

impl ArtChoice {
    pub fn image(&self, kind: ArtKind) -> Option<&ArtImage> {
        self.images
            .iter()
            .find_map(|(k, image)| (*k == kind).then_some(image))
    }
}

/// A source of game matches and images.
pub trait ArtSource: Sync {
    /// Returns the games matching `term`, best first.
    fn search(&self, term: &str) -> Result<Vec<ArtGame>, ArtError>;
    /// Returns the images of `kind` for the game, best first; empty if it has none.
    fn images(&self, game_id: u64, kind: ArtKind) -> Result<Vec<ArtImage>, ArtError>;
    fn download(&self, url: &str) -> Result<Vec<u8>, ArtError>;
}

/// The SteamGridDB v2 API.
pub struct SteamGridDb {
    agent: ureq::Agent,
    api_key: String,
}

#[derive(Deserialize)]
struct ApiResponse<T> {
    success: bool,
    data: Option<T>,
}

impl SteamGridDb {
    pub fn new(api_key: impl Into<String>) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .user_agent(crate::user_agent())
            .build()
            .into();
        Self {
            agent,
            api_key: api_key.into(),
        }
    }

    fn get_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Option<T>, ArtError> {
        let mut request = self
            .agent
            .get(format!("{API_BASE}{path}"))
            .header("Authorization", format!("Bearer {}", self.api_key));
        for (key, value) in query {
            request = request.query(*key, *value);
        }
        let response: ApiResponse<T> = match request.call() {
            Ok(mut response) => response
                .body_mut()
                .read_json()
                .map_err(|e| ArtError::BadResponse(e.to_string()))?,
            // SteamGridDB answers 404 when a game has no images of a type.
            Err(ureq::Error::StatusCode(404)) => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        if !response.success {
            return Err(ArtError::BadResponse(format!("{path}: success = false")));
        }
        Ok(response.data)
    }
}

impl ArtSource for SteamGridDb {
    fn search(&self, term: &str) -> Result<Vec<ArtGame>, ArtError> {
        let path = format!("/search/autocomplete/{}", percent_encode(term));
        Ok(self.get_json(&path, &[])?.unwrap_or_default())
    }

    /// Tries each size in order and returns the first non-empty list; the wide capsule
    /// falls back to the older 460×215 size, which Steam also accepts.
    fn images(&self, game_id: u64, kind: ArtKind) -> Result<Vec<ArtImage>, ArtError> {
        let (endpoint, sizes, mimes): (_, &[Option<&str>], _) = match kind {
            ArtKind::Portrait => ("grids", &[Some("600x900")], "image/png,image/jpeg"),
            ArtKind::Wide => (
                "grids",
                &[Some("920x430"), Some("460x215")],
                "image/png,image/jpeg",
            ),
            ArtKind::Hero => ("heroes", &[None], "image/png,image/jpeg"),
            ArtKind::Logo => ("logos", &[None], "image/png"),
            ArtKind::Icon => ("icons", &[None], "image/png,image/vnd.microsoft.icon"),
        };
        for size in sizes {
            let mut query = vec![
                ("types", "static"),
                ("nsfw", "false"),
                ("humor", "false"),
                ("mimes", mimes),
            ];
            if let Some(size) = size {
                query.push(("dimensions", size));
            }
            let images: Option<Vec<ArtImage>> =
                self.get_json(&format!("/{endpoint}/game/{game_id}"), &query)?;
            if let Some(images) = images.filter(|i| !i.is_empty()) {
                return Ok(images);
            }
        }
        Ok(Vec::new())
    }

    fn download(&self, url: &str) -> Result<Vec<u8>, ArtError> {
        Ok(self
            .agent
            .get(url)
            .call()?
            .body_mut()
            .with_config()
            .limit(MAX_IMAGE_BYTES)
            .read_to_vec()?)
    }
}

/// Percent-encodes everything except RFC 3986 unreserved characters.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtOutcome {
    /// Downloaded; the path is the final location in `grid/`.
    Saved(PathBuf),
    /// The slot already had a file, which is kept.
    Exists(PathBuf),
    NotFound,
    Failed(String),
}

/// Art results for one shortcut.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArtReport {
    /// The SteamGridDB game the search matched.
    pub matched: Option<String>,
    /// Set when the search itself failed or found nothing.
    pub error: Option<String>,
    /// Set when the search found nothing; `error` then says so.
    pub no_match: bool,
    pub images: Vec<(ArtKind, ArtOutcome)>,
}

impl ArtReport {
    /// Returns the final icon path if an icon was saved or already present.
    pub fn icon(&self) -> Option<&Path> {
        self.images
            .iter()
            .find_map(|(kind, outcome)| match outcome {
                ArtOutcome::Saved(p) | ArtOutcome::Exists(p) if *kind == ArtKind::Icon => {
                    Some(p.as_path())
                }
                _ => None,
            })
    }
}

/// A downloaded file waiting in the staging folder.
#[derive(Debug)]
pub struct StagedFile {
    pub staged: PathBuf,
    pub target: PathBuf,
}

/// Searches `term`, downloads the first image of each kind into `staging`, and returns
/// the report (with final paths in `grid`) and the staged files. Slots that already
/// hold a file in `grid` are not downloaded.
pub fn fetch(
    source: &dyn ArtSource,
    term: &str,
    app_id: u32,
    grid: &Path,
    staging: &Path,
) -> (ArtReport, Vec<StagedFile>) {
    let mut report = ArtReport::default();
    let game = match matches(source, term) {
        Ok(games) => games.into_iter().next(),
        Err(err) => {
            report.error = Some(err.to_string());
            return (report, Vec::new());
        }
    };
    let Some(game) = game else {
        report.error = Some(format!("no SteamGridDB match for \"{term}\""));
        report.no_match = true;
        return (report, Vec::new());
    };
    report.matched = Some(game.name.clone());
    let staged = stage_slots(source, &mut report, app_id, grid, staging, |kind| {
        Ok(source.images(game.id, kind)?.into_iter().next())
    });
    (report, staged)
}

/// Downloads the images of `choice` into `staging` like [`fetch`]. Slots that already
/// hold a file in `grid` are not downloaded.
pub fn fetch_chosen(
    source: &dyn ArtSource,
    choice: &ArtChoice,
    app_id: u32,
    grid: &Path,
    staging: &Path,
) -> (ArtReport, Vec<StagedFile>) {
    let mut report = ArtReport {
        matched: Some(choice.game.name.clone()),
        ..Default::default()
    };
    let staged = stage_slots(source, &mut report, app_id, grid, staging, |kind| {
        Ok(choice.image(kind).cloned())
    });
    (report, staged)
}

/// Stages the image `pick` returns for each empty slot and records each outcome.
fn stage_slots(
    source: &dyn ArtSource,
    report: &mut ArtReport,
    app_id: u32,
    grid: &Path,
    staging: &Path,
    pick: impl Fn(ArtKind) -> Result<Option<ArtImage>, ArtError>,
) -> Vec<StagedFile> {
    let mut staged = Vec::new();
    for kind in ArtKind::ALL {
        if let Some(existing) = slot_file(grid, app_id, kind) {
            report.images.push((kind, ArtOutcome::Exists(existing)));
            continue;
        }
        let outcome = match pick(kind) {
            Ok(None) => ArtOutcome::NotFound,
            Ok(Some(image)) => match stage(source, &image, kind, app_id, grid, staging) {
                Ok(file) => {
                    let target = file.target.clone();
                    staged.push(file);
                    ArtOutcome::Saved(target)
                }
                Err(reason) => ArtOutcome::Failed(reason),
            },
            Err(err) => ArtOutcome::Failed(err.to_string()),
        };
        report.images.push((kind, outcome));
    }
    staged
}

/// Downloads `image` into `staging` under the slot's file name, with `target` in `grid`.
fn stage(
    source: &dyn ArtSource,
    image: &ArtImage,
    kind: ArtKind,
    app_id: u32,
    grid: &Path,
    staging: &Path,
) -> Result<StagedFile, String> {
    let ext = extension(image).ok_or_else(|| {
        ArtError::BadResponse(format!("unsupported image type for {}", image.url)).to_string()
    })?;
    let bytes = source.download(&image.url).map_err(|e| e.to_string())?;
    let file_name = format!("{}.{ext}", kind.file_stem(app_id));
    let staged = staging.join(&file_name);
    fs::write(&staged, bytes).map_err(|e| e.to_string())?;
    Ok(StagedFile {
        staged,
        target: grid.join(file_name),
    })
}

/// Returns the file extension for an image from its MIME type, else from its URL.
fn extension(image: &ArtImage) -> Option<&'static str> {
    let from_mime = match image.mime.as_deref() {
        Some("image/png") => Some("png"),
        Some("image/jpeg") => Some("jpg"),
        Some("image/vnd.microsoft.icon" | "image/x-icon") => Some("ico"),
        _ => None,
    };
    from_mime.or_else(|| {
        let ext = image.url.rsplit('.').next()?.to_ascii_lowercase();
        match ext.as_str() {
            "png" => Some("png"),
            "jpg" | "jpeg" => Some("jpg"),
            "ico" => Some("ico"),
            _ => None,
        }
    })
}

/// Returns the art files of `app_id` that exist in `grid`, in any known format.
pub fn grid_files(grid: &Path, app_id: u32) -> Vec<PathBuf> {
    ArtKind::ALL
        .iter()
        .flat_map(|kind| {
            let stem = kind.file_stem(app_id);
            KNOWN_EXTENSIONS
                .iter()
                .map(move |ext| grid.join(format!("{stem}.{ext}")))
        })
        .filter(|p| p.is_file())
        .collect()
}

/// Returns the file in the `kind` slot of `app_id` in `grid`, if there is one.
pub fn slot_file(grid: &Path, app_id: u32, kind: ArtKind) -> Option<PathBuf> {
    let stem = kind.file_stem(app_id);
    KNOWN_EXTENSIONS
        .iter()
        .map(|ext| grid.join(format!("{stem}.{ext}")))
        .find(|p| p.exists())
}

/// Searches each of [`names::search_variants`] of `term` and returns the matches of the
/// first variant that has any, best first.
pub fn matches(source: &dyn ArtSource, term: &str) -> Result<Vec<ArtGame>, ArtError> {
    for variant in names::search_variants(term) {
        let games = source.search(&variant)?;
        if !games.is_empty() {
            return Ok(games);
        }
    }
    Ok(Vec::new())
}

/// Returns the title of the best SteamGridDB match for `term`, or `None` if nothing
/// matches.
pub fn find_title(source: &dyn ArtSource, term: &str) -> Result<Option<String>, ArtError> {
    Ok(matches(source, term)?
        .into_iter()
        .next()
        .map(|game| game.name))
}

/// Returns the top match for `term` and its first portrait, the art an import without a
/// choice downloads. Returns `None` if nothing matches.
pub fn portrait_preview(
    source: &dyn ArtSource,
    term: &str,
) -> Result<Option<(ArtGame, Option<ArtImage>)>, ArtError> {
    let Some(game) = matches(source, term)?.into_iter().next() else {
        return Ok(None);
    };
    let portrait = source
        .images(game.id, ArtKind::Portrait)?
        .into_iter()
        .next();
    Ok(Some((game, portrait)))
}

/// Returns the icon file of `app_id` in `grid` when the shortcut's `icon` field is empty
/// or names a missing file. Steam takes a shortcut's icon from the `icon` field only and
/// ignores `<appid>_icon` files in `grid/`, so such a file must be linked in the field.
pub fn unused_icon(grid: &Path, app_id: u32, icon_field: &str) -> Option<PathBuf> {
    let field = crate::shortcuts::unquote(icon_field);
    if !field.is_empty() && Path::new(field).is_file() {
        return None;
    }
    slot_file(grid, app_id, ArtKind::Icon)
}

/// Returns the kinds of art `app_id` has no file for in `grid`.
pub fn missing_kinds(grid: &Path, app_id: u32) -> Vec<ArtKind> {
    ArtKind::ALL
        .into_iter()
        .filter(|kind| slot_file(grid, app_id, *kind).is_none())
        .collect()
}

/// Downloads the art `app_id` is missing in `grid`, searching by `term`, and moves it
/// into place. Never replaces a file. Searches nothing when no slot is empty. Steam may
/// be running: only `grid/` is written.
pub fn fill_missing(
    source: &dyn ArtSource,
    term: &str,
    app_id: u32,
    grid: &Path,
) -> std::io::Result<ArtReport> {
    if missing_kinds(grid, app_id).is_empty() {
        let images = ArtKind::ALL
            .into_iter()
            .filter_map(|kind| {
                slot_file(grid, app_id, kind).map(|path| (kind, ArtOutcome::Exists(path)))
            })
            .collect();
        return Ok(ArtReport {
            images,
            ..Default::default()
        });
    }
    fs::create_dir_all(grid)?;
    // Dropping `staging` deletes any file that was not moved into `grid`.
    let staging = tempfile::Builder::new()
        .prefix(".steamshelve-staging-")
        .tempdir_in(grid)?;
    let (mut report, staged) = fetch(source, term, app_id, grid, staging.path());
    for (target, reason) in commit(&staged) {
        if let Some((_, outcome)) = report
            .images
            .iter_mut()
            .find(|(_, o)| *o == ArtOutcome::Saved(target.clone()))
        {
            *outcome = ArtOutcome::Failed(reason);
        }
    }
    Ok(report)
}

/// Downloads `images` and puts each into its slot of `app_id` in `grid`. First moves the
/// files the slot held into `grid/`[`BACKUP_DIR`], keeping the newest 5 per slot. A slot
/// whose download fails keeps its file. Steam may be running: only `grid/` is written.
pub fn replace(
    source: &dyn ArtSource,
    app_id: u32,
    grid: &Path,
    images: &[(ArtKind, ArtImage)],
) -> std::io::Result<ArtReport> {
    fs::create_dir_all(grid)?;
    // Dropping `staging` deletes any file that was not moved into `grid`.
    let staging = tempfile::Builder::new()
        .prefix(".steamshelve-staging-")
        .tempdir_in(grid)?;
    let mut report = ArtReport::default();
    for (kind, image) in images {
        let outcome = match stage(source, image, *kind, app_id, grid, staging.path()) {
            Ok(file) => match swap_in(grid, app_id, *kind, &file) {
                Ok(()) => ArtOutcome::Saved(file.target),
                Err(err) => ArtOutcome::Failed(err.to_string()),
            },
            Err(reason) => ArtOutcome::Failed(reason),
        };
        report.images.push((*kind, outcome));
    }
    Ok(report)
}

/// Writes a bundled PNG. An explicit replacement backs up the previous slot.
pub(crate) fn write_bundled(
    grid: &Path,
    app_id: u32,
    kind: ArtKind,
    bytes: &[u8],
    replace: bool,
) -> std::io::Result<()> {
    use std::io::Write;

    let target = grid.join(format!("{}.png", kind.file_stem(app_id)));
    if !replace && slot_file(grid, app_id, kind).is_some() {
        return Ok(());
    }
    let mut temp = tempfile::NamedTempFile::new_in(grid)?;
    temp.write_all(bytes)?;
    if replace {
        let temp = temp.into_temp_path();
        let staged = StagedFile {
            staged: temp.to_path_buf(),
            target,
        };
        swap_in(grid, app_id, kind, &staged)
    } else {
        match temp.persist_noclobber(target) {
            Ok(_) => Ok(()),
            Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(err) => Err(err.error),
        }
    }
}

/// Moves every file of the slot into the backup folder, then moves `file` into place.
fn swap_in(grid: &Path, app_id: u32, kind: ArtKind, file: &StagedFile) -> std::io::Result<()> {
    let stem = kind.file_stem(app_id);
    let backups = grid.join(BACKUP_DIR);
    fs::create_dir_all(&backups)?;
    let stamp = jiff::Zoned::now().strftime("%Y%m%d-%H%M%S-%3f").to_string();
    for ext in KNOWN_EXTENSIONS {
        let old = grid.join(format!("{stem}.{ext}"));
        if old.exists() {
            fs::rename(&old, backups.join(format!("{stem}.{stamp}.{ext}")))?;
        }
    }
    fs::rename(&file.staged, &file.target)?;
    prune_backups(&backups, &stem)
}

/// Deletes the oldest backups of the slot `stem` beyond [`SLOT_BACKUPS`]. Backup names
/// sort by time.
fn prune_backups(backups: &Path, stem: &str) -> std::io::Result<()> {
    let prefix = format!("{stem}.");
    let mut files: Vec<PathBuf> = fs::read_dir(backups)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix))
        })
        .collect();
    files.sort();
    let excess = files.len().saturating_sub(SLOT_BACKUPS);
    for old in &files[..excess] {
        fs::remove_file(old)?;
    }
    Ok(())
}

/// Moves staged files into place. Never replaces a file that appeared in the meantime.
/// Returns the targets that could not be moved, with the reason.
pub fn commit(staged: &[StagedFile]) -> Vec<(PathBuf, String)> {
    let mut failures = Vec::new();
    for file in staged {
        if file.target.exists() {
            failures.push((file.target.clone(), "a file already exists".into()));
            continue;
        }
        if let Err(err) = fs::rename(&file.staged, &file.target) {
            failures.push((file.target.clone(), err.to_string()));
        }
    }
    failures
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An art source with fixed answers. Every kind has a PNG except `missing`.
    pub struct FakeSource {
        pub game: Option<&'static str>,
        pub missing: Vec<ArtKind>,
    }

    pub fn game(id: u64, name: &str) -> ArtGame {
        ArtGame {
            id,
            name: name.into(),
            release_date: None,
        }
    }

    pub fn image(url: &str, mime: Option<&str>) -> ArtImage {
        ArtImage {
            url: url.into(),
            thumb: None,
            mime: mime.map(Into::into),
            width: None,
            height: None,
        }
    }

    impl ArtSource for FakeSource {
        fn search(&self, _term: &str) -> Result<Vec<ArtGame>, ArtError> {
            Ok(self.game.map(|name| game(7, name)).into_iter().collect())
        }

        fn images(&self, _id: u64, kind: ArtKind) -> Result<Vec<ArtImage>, ArtError> {
            if self.missing.contains(&kind) {
                return Ok(Vec::new());
            }
            let mime = if kind == ArtKind::Icon {
                "image/vnd.microsoft.icon"
            } else {
                "image/png"
            };
            Ok(vec![
                image(&format!("https://cdn.example/{}", kind.label()), Some(mime)),
                image(
                    &format!("https://cdn.example/{}-2", kind.label()),
                    Some(mime),
                ),
            ])
        }

        fn download(&self, url: &str) -> Result<Vec<u8>, ArtError> {
            Ok(url.as_bytes().to_vec())
        }
    }

    #[test]
    fn file_names_follow_steam_grid_slots() {
        let stems: Vec<_> = ArtKind::ALL.iter().map(|k| k.file_stem(42)).collect();
        assert_eq!(stems, ["42p", "42", "42_hero", "42_logo", "42_icon"]);
    }

    #[test]
    fn fetch_stages_every_kind_and_commit_moves_them() {
        let dir = tempfile::tempdir().unwrap();
        let (grid, staging) = (dir.path().join("grid"), dir.path().join("staging"));
        fs::create_dir_all(&grid).unwrap();
        fs::create_dir_all(&staging).unwrap();
        let source = FakeSource {
            game: Some("Celeste"),
            missing: vec![ArtKind::Hero],
        };

        let (report, staged) = fetch(&source, "Celeste", 42, &grid, &staging);
        assert_eq!(report.matched.as_deref(), Some("Celeste"));
        assert_eq!(report.images[2], (ArtKind::Hero, ArtOutcome::NotFound));
        assert_eq!(report.icon(), Some(grid.join("42_icon.ico").as_path()));
        assert_eq!(staged.len(), 4);
        assert!(!grid.join("42p.png").exists());

        assert!(commit(&staged).is_empty());
        assert_eq!(
            fs::read(grid.join("42p.png")).unwrap(),
            b"https://cdn.example/portrait"
        );
        assert!(grid.join("42_icon.ico").exists());
    }

    #[test]
    fn fetch_keeps_existing_files_in_any_known_format() {
        let dir = tempfile::tempdir().unwrap();
        let grid = dir.path().to_path_buf();
        fs::write(grid.join("42p.jpg"), b"mine").unwrap();
        let source = FakeSource {
            game: Some("Celeste"),
            missing: vec![],
        };
        let (report, staged) = fetch(&source, "Celeste", 42, &grid, &grid);
        assert_eq!(
            report.images[0],
            (ArtKind::Portrait, ArtOutcome::Exists(grid.join("42p.jpg")))
        );
        assert!(staged.iter().all(|s| !s.target.ends_with("42p.png")));
        assert_eq!(fs::read(grid.join("42p.jpg")).unwrap(), b"mine");
    }

    #[test]
    fn fetch_reports_no_match() {
        let dir = tempfile::tempdir().unwrap();
        let source = FakeSource {
            game: None,
            missing: vec![],
        };
        let (report, staged) = fetch(&source, "Nothing", 42, dir.path(), dir.path());
        assert!(report.error.is_some() && report.no_match);
        assert!(report.images.is_empty() && staged.is_empty());
    }

    #[test]
    fn commit_never_replaces_a_file_that_appeared() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("s.png");
        let target = dir.path().join("t.png");
        fs::write(&staged, b"new").unwrap();
        fs::write(&target, b"old").unwrap();
        let failures = commit(&[StagedFile {
            staged,
            target: target.clone(),
        }]);
        assert_eq!(failures.len(), 1);
        assert_eq!(fs::read(target).unwrap(), b"old");
    }

    #[test]
    fn fetch_retries_the_case_split_name() {
        struct OnlySpaced;
        impl ArtSource for OnlySpaced {
            fn search(&self, term: &str) -> Result<Vec<ArtGame>, ArtError> {
                Ok((term == "Hyper Light Drifter")
                    .then(|| game(1, term))
                    .into_iter()
                    .collect())
            }
            fn images(&self, _: u64, _: ArtKind) -> Result<Vec<ArtImage>, ArtError> {
                Ok(Vec::new())
            }
            fn download(&self, _: &str) -> Result<Vec<u8>, ArtError> {
                Ok(Vec::new())
            }
        }
        assert_eq!(
            find_title(&OnlySpaced, "HyperLightDrifter")
                .unwrap()
                .as_deref(),
            Some("Hyper Light Drifter")
        );
    }

    #[test]
    fn fill_missing_downloads_only_empty_slots() {
        let dir = tempfile::tempdir().unwrap();
        let grid = dir.path().join("grid");
        fs::create_dir_all(&grid).unwrap();
        fs::write(grid.join("42p.jpg"), b"mine").unwrap();
        let source = FakeSource {
            game: Some("Celeste"),
            missing: vec![ArtKind::Hero],
        };
        assert_eq!(missing_kinds(&grid, 42).len(), 4);

        let report = fill_missing(&source, "Celeste", 42, &grid).unwrap();
        assert_eq!(report.matched.as_deref(), Some("Celeste"));
        assert_eq!(fs::read(grid.join("42p.jpg")).unwrap(), b"mine");
        assert_eq!(missing_kinds(&grid, 42), [ArtKind::Hero]);
        assert!(report.icon().is_some());
        let leftovers = fs::read_dir(&grid)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".steamshelve-staging")
            })
            .count();
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn fill_missing_searches_nothing_when_every_slot_has_art() {
        struct NoNetwork;
        impl ArtSource for NoNetwork {
            fn search(&self, _: &str) -> Result<Vec<ArtGame>, ArtError> {
                panic!("searched")
            }
            fn images(&self, _: u64, _: ArtKind) -> Result<Vec<ArtImage>, ArtError> {
                panic!("listed images")
            }
            fn download(&self, _: &str) -> Result<Vec<u8>, ArtError> {
                panic!("downloaded")
            }
        }
        let dir = tempfile::tempdir().unwrap();
        for stem in ["7p", "7", "7_hero", "7_logo", "7_icon"] {
            fs::write(dir.path().join(format!("{stem}.png")), b"x").unwrap();
        }
        let report = fill_missing(&NoNetwork, "x", 7, dir.path()).unwrap();
        assert_eq!(report.images.len(), 5);
    }

    #[test]
    fn fetch_chosen_downloads_the_picked_images_only() {
        let dir = tempfile::tempdir().unwrap();
        let grid = dir.path().to_path_buf();
        let source = FakeSource {
            game: Some("Celeste"),
            missing: vec![],
        };
        let choice = ArtChoice {
            game: game(9, "Celeste Classic"),
            images: vec![(
                ArtKind::Hero,
                image("https://cdn.example/hero-2", Some("image/jpeg")),
            )],
        };
        let (report, staged) = fetch_chosen(&source, &choice, 42, &grid, &grid);
        assert_eq!(report.matched.as_deref(), Some("Celeste Classic"));
        assert_eq!(report.images[0], (ArtKind::Portrait, ArtOutcome::NotFound));
        assert_eq!(
            report.images[2],
            (ArtKind::Hero, ArtOutcome::Saved(grid.join("42_hero.jpg")))
        );
        assert_eq!(staged.len(), 1);
        assert_eq!(
            fs::read(&staged[0].staged).unwrap(),
            b"https://cdn.example/hero-2"
        );
    }

    #[test]
    fn replace_backs_up_every_file_of_the_slot() {
        let dir = tempfile::tempdir().unwrap();
        let grid = dir.path().join("grid");
        fs::create_dir_all(&grid).unwrap();
        fs::write(grid.join("42p.jpg"), b"old jpg").unwrap();
        fs::write(grid.join("42p.png"), b"old png").unwrap();
        fs::write(grid.join("42_hero.png"), b"hero").unwrap();
        let source = FakeSource {
            game: None,
            missing: vec![],
        };
        let picks = [(
            ArtKind::Portrait,
            image("https://cdn.example/portrait-2", Some("image/png")),
        )];

        let report = replace(&source, 42, &grid, &picks).unwrap();
        assert_eq!(
            report.images,
            [(ArtKind::Portrait, ArtOutcome::Saved(grid.join("42p.png")))]
        );
        assert_eq!(
            fs::read(grid.join("42p.png")).unwrap(),
            b"https://cdn.example/portrait-2"
        );
        assert!(!grid.join("42p.jpg").exists());
        assert_eq!(fs::read(grid.join("42_hero.png")).unwrap(), b"hero");
        let mut backed_up: Vec<Vec<u8>> = fs::read_dir(grid.join(BACKUP_DIR))
            .unwrap()
            .map(|e| fs::read(e.unwrap().path()).unwrap())
            .collect();
        backed_up.sort();
        assert_eq!(backed_up, [b"old jpg".to_vec(), b"old png".to_vec()]);
        assert_eq!(fs::read_dir(&grid).unwrap().count(), 3);
    }

    #[test]
    fn replace_keeps_the_newest_backups_per_slot() {
        let dir = tempfile::tempdir().unwrap();
        let backups = dir.path().join(BACKUP_DIR);
        fs::create_dir_all(&backups).unwrap();
        for i in 0..7 {
            fs::write(backups.join(format!("42p.2026010{i}-000000-000.png")), b"").unwrap();
        }
        fs::write(backups.join("42.20260101-000000-000.png"), b"").unwrap();
        prune_backups(&backups, "42p").unwrap();
        let mut left: Vec<String> = fs::read_dir(&backups)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left.len(), 6);
        assert_eq!(left[0], "42.20260101-000000-000.png");
        assert_eq!(left[1], "42p.20260102-000000-000.png");
    }

    #[test]
    fn replace_keeps_the_old_file_when_the_download_fails() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("42_logo.png"), b"mine").unwrap();
        let source = FakeSource {
            game: None,
            missing: vec![],
        };
        let picks = [(ArtKind::Logo, image("https://cdn.example/x.webp", None))];
        let report = replace(&source, 42, dir.path(), &picks).unwrap();
        assert!(matches!(report.images[0].1, ArtOutcome::Failed(_)));
        assert_eq!(fs::read(dir.path().join("42_logo.png")).unwrap(), b"mine");
    }

    #[test]
    fn portrait_preview_returns_the_top_match_and_its_first_portrait() {
        let source = FakeSource {
            game: Some("Celeste"),
            missing: vec![],
        };
        let (game, portrait) = portrait_preview(&source, "Celeste").unwrap().unwrap();
        assert_eq!(game.name, "Celeste");
        assert_eq!(portrait.unwrap().url, "https://cdn.example/portrait");

        let none = FakeSource {
            game: None,
            missing: vec![],
        };
        assert_eq!(portrait_preview(&none, "x").unwrap(), None);
    }

    #[test]
    fn unused_icon_finds_grid_icons_the_field_does_not_name() {
        let dir = tempfile::tempdir().unwrap();
        let grid = dir.path();
        assert_eq!(unused_icon(grid, 42, ""), None);

        let icon = grid.join("42_icon.ico");
        fs::write(&icon, b"x").unwrap();
        let other = grid.join("heroic.jpg");
        fs::write(&other, b"x").unwrap();
        assert_eq!(unused_icon(grid, 42, ""), Some(icon.clone()));
        let missing = grid.join("42_icon.png").display().to_string();
        assert_eq!(unused_icon(grid, 42, &missing), Some(icon.clone()));
        assert_eq!(unused_icon(grid, 42, &icon.display().to_string()), None);
        assert_eq!(
            unused_icon(grid, 42, &format!("\"{}\"", icon.display())),
            None
        );
        assert_eq!(unused_icon(grid, 42, &other.display().to_string()), None);
    }

    #[test]
    fn extension_prefers_mime_then_url() {
        assert_eq!(extension(&image("x.bin", Some("image/jpeg"))), Some("jpg"));
        assert_eq!(extension(&image("x.PNG", None)), Some("png"));
        assert_eq!(extension(&image("x.webp", Some("image/webp"))), None);
    }

    /// Calls the real API. Run with `cargo test -p steamshelve-core -- --ignored`; uses
    /// `STEAMSHELVE_SGDB_KEY` when set, else checks that a bad key is rejected.
    #[test]
    #[ignore = "needs network"]
    fn steamgriddb_live() {
        let Some(key) = std::env::var(crate::config::API_KEY_ENV).ok() else {
            let err = SteamGridDb::new("invalid").search("Celeste").unwrap_err();
            assert!(matches!(err, ArtError::Unauthorized), "{err}");
            return;
        };
        let api = SteamGridDb::new(key);
        let games = api.search("Celeste").unwrap();
        let game = games.first().expect("a match");
        eprintln!("matched {game:?}, {} matches", games.len());
        for kind in ArtKind::ALL {
            let images = api.images(game.id, kind).unwrap();
            eprintln!(
                "{}: {} images, first {:?}",
                kind.label(),
                images.len(),
                images.first()
            );
            for image in &images {
                assert!(extension(image).is_some(), "{image:?}");
            }
        }
        let eleven = &api.search("Eleven Table Tennis").unwrap()[0];
        assert!(!api.images(eleven.id, ArtKind::Wide).unwrap().is_empty());
        let portrait = &api.images(game.id, ArtKind::Portrait).unwrap()[0];
        let thumb = portrait.thumb.as_deref().expect("a thumbnail");
        assert!(!api.download(thumb).unwrap().is_empty());
        assert!(!api.download(&portrait.url).unwrap().is_empty());
    }

    #[test]
    fn percent_encode_escapes_reserved_characters() {
        assert_eq!(
            percent_encode("Half-Life 2: Ep/1"),
            "Half-Life%202%3A%20Ep%2F1"
        );
    }
}
