//! The SteamShelve window: the game list, its controls, and the import flow.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

use eframe::egui::{self, Color32, RichText};
use steamshelve_core::apply::{self, Progress, Report};
use steamshelve_core::art::{
    self, ArtChoice, ArtGame, ArtImage, ArtKind, ArtOutcome, ArtReport, ArtSource, SteamGridDb,
};
use steamshelve_core::cloud;
use steamshelve_core::config::{self, Settings};
use steamshelve_core::manage;
use steamshelve_core::plan::{self, Candidate, PlanContext, Status, Warning};
use steamshelve_core::saves::{self, Manifest};
use steamshelve_core::scan::{self, FoundGame};
use steamshelve_core::setup;
use steamshelve_core::shortcuts::{self, ShortcutsFile};
use steamshelve_core::steam::{self, InstalledGame, SteamRoot, SteamUser};
use steamshelve_core::sync::{Outcome, Side, SyncSetup, parallel_map};
use steamshelve_core::sync_log::Level;

use crate::art_panel::{ArtPanel, PanelAction, Target, Thumbs, file_key};
use crate::cards::{self, Card, Picture};
use crate::manager::{Action, Manager, TitleCheck, title_check_ui};
use crate::run;
use crate::setup_ui::{DraftAction, SyncDraft};
use crate::sync_ui::{SavesAction, SavesPanel, SyncView, outcome_text, short_time, used_note};
use crate::table;
use crate::worker::{Msg, Worker};

const GREEN: Color32 = Color32::from_rgb(90, 180, 100);
const ORANGE: Color32 = Color32::from_rgb(230, 150, 60);
const BLUE: Color32 = Color32::from_rgb(100, 150, 230);
const RED: Color32 = Color32::from_rgb(220, 90, 90);
/// Narrowest width of the art panel.
const PANEL_MIN_WIDTH: f32 = 300.0;
/// Width the list keeps next to the art panel when the panel is resized.
const LIST_MIN_WIDTH: f32 = 360.0;

/// The Steam install the list is checked against.
struct SteamState {
    root: SteamRoot,
    users: Vec<SteamUser>,
    user: usize,
    shortcuts: ShortcutsFile,
    /// The shortcuts.vdf bytes `shortcuts` was parsed from; empty if there is no file.
    bytes: Vec<u8>,
    steam_games: Vec<InstalledGame>,
    /// Portrait files in `grid/` by shortcut name.
    portraits: HashMap<String, PathBuf>,
}

impl SteamState {
    fn load(settings: &Settings, preferred_user: Option<u32>) -> Result<Self, String> {
        let root = SteamRoot::locate(settings.steam_dir.as_deref()).map_err(|e| e.to_string())?;
        let users = root.users().map_err(|e| e.to_string())?;
        if users.is_empty() {
            return Err("No Steam users found. Log in to Steam once.".into());
        }
        let user = preferred_user
            .and_then(|id| users.iter().position(|u| u.account_id == id))
            .unwrap_or(0);
        let libraries = root.libraries().map_err(|e| e.to_string())?;
        let path = shortcuts::shortcuts_path(&root.path, users[user].account_id);
        let (shortcuts, bytes) =
            ShortcutsFile::load_with_bytes(&path).map_err(|e| e.to_string())?;
        let grid = path.parent().unwrap_or(Path::new(".")).join("grid");
        let portraits = shortcuts
            .shortcuts()
            .iter()
            .filter_map(|s| {
                art::slot_file(&grid, s.app_id, ArtKind::Portrait).map(|p| (s.name.to_owned(), p))
            })
            .collect();
        Ok(Self {
            portraits,
            steam_games: steam::installed_games(&libraries),
            root,
            users,
            user,
            shortcuts,
            bytes,
        })
    }

    fn account_id(&self) -> u32 {
        self.users[self.user].account_id
    }

    fn shortcuts_path(&self) -> PathBuf {
        shortcuts::shortcuts_path(&self.root.path, self.account_id())
    }

    fn grid(&self) -> PathBuf {
        let path = self.shortcuts_path();
        path.parent().unwrap_or(Path::new(".")).join("grid")
    }

    fn context(&self) -> PlanContext<'_> {
        PlanContext {
            existing: self.shortcuts.shortcuts(),
            steam_games: self.steam_games.clone(),
            flatpak: self.root.flatpak,
        }
    }
}

/// One game or picked executable in the list.
struct Row {
    /// The scanned folder this row came from; `None` for a picked file.
    folder: Option<PathBuf>,
    /// The game folder for a scanned game.
    game_dir: Option<PathBuf>,
    /// Executables to choose from, best first.
    exes: Vec<PathBuf>,
    exe: PathBuf,
    name: String,
    checked: bool,
    excluded: bool,
    /// True once the user changed the checkbox; the status no longer sets it.
    touched: bool,
    status: Status,
    warnings: Vec<Warning>,
    /// The name checked on SteamGridDB and the result.
    title: Option<(String, TitleCheck)>,
    /// The name used for sorting and search; updated when the name field loses focus, so
    /// a row does not move while its name is typed.
    sorted_name: String,
    /// Art picked in the art panel; the top SteamGridDB match when `None`.
    art: Option<ArtChoice>,
}

impl Row {
    /// Returns the path that identifies the row: the game folder, else the executable.
    fn key(&self) -> &Path {
        self.game_dir.as_deref().unwrap_or(&self.exe)
    }

    fn exclusion_label(&self) -> String {
        let action = if self.excluded { "Include" } else { "Exclude" };
        format!("{action} {} ({})", self.name, self.key().display())
    }

    fn can_check(&self) -> bool {
        !self.excluded && matches!(self.status, Status::New | Status::SteamGame { .. })
    }

    /// Returns the name used for sorting and search.
    fn sort_name(&self) -> &str {
        if self.sorted_name.is_empty() {
            &self.name
        } else {
            &self.sorted_name
        }
    }

    fn will_import(&self) -> bool {
        !self.excluded && self.checked && self.status.is_new()
    }

    fn exe_label(&self, exe: &Path) -> String {
        self.game_dir
            .as_deref()
            .and_then(|dir| exe.strip_prefix(dir).ok())
            .unwrap_or(exe)
            .display()
            .to_string()
    }
}

/// Status categories for filtering, grouping and sorting, in display order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Category {
    New,
    SteamGame,
    Imported,
    Unusable,
}

impl Category {
    const ALL: [Category; 4] = [
        Category::New,
        Category::SteamGame,
        Category::Imported,
        Category::Unusable,
    ];

    fn of(status: &Status) -> Self {
        match status {
            Status::New => Category::New,
            Status::SteamGame { .. } => Category::SteamGame,
            Status::AlreadyImported { .. } => Category::Imported,
            Status::DuplicateInBatch | Status::NotAFile | Status::NoExecutable => {
                Category::Unusable
            }
        }
    }

    fn label(self) -> &'static str {
        match self {
            Category::New => "New",
            Category::SteamGame => "Steam game",
            Category::Imported => "Already imported",
            Category::Unusable => "No executable",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Category::New => "Games that can be imported",
            Category::SteamGame => "Inside the folder of a game Steam installed",
            Category::Imported => "Already a shortcut in Steam",
            Category::Unusable => "No executable found, not an executable, or listed twice",
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GroupBy {
    None,
    Folder,
    Status,
}

impl GroupBy {
    fn label(self) -> &'static str {
        match self {
            GroupBy::None => "None",
            GroupBy::Folder => "Folder",
            GroupBy::Status => "Status",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Name,
    Status,
}

/// Rows shown under one group header, in display order.
struct Group {
    key: String,
    label: String,
    rows: Vec<usize>,
}

/// Returns true for rows of Steam tools (Proton, runtimes), which are never listed.
/// Shows the empty Import list text.
fn empty_import(ui: &mut egui::Ui) {
    ui.centered_and_justified(|ui| {
        ui.label("Add folders to scan for games, or add executables directly.");
    });
}

fn is_tool_row(row: &Row) -> bool {
    matches!(&row.status, Status::SteamGame { name } if steam::is_steam_tool(name))
}

/// One line of the Import table.
#[derive(Clone, Copy)]
enum Line {
    /// The header of the group at this index.
    Group(usize),
    /// The row at this index.
    Row(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Import,
    Shortcuts,
}

/// Work that waits for Steam to exit.
#[derive(Clone, Copy)]
enum AfterClose {
    /// Saves the Shortcuts tab.
    Save {
        delete_art: bool,
    },
    Import,
}

enum ImportState {
    Idle,
    Running(String),
    Done(Result<Report, String>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsSection {
    General,
    Sync,
    Transfer,
}

struct SettingsDraft {
    touch_layout: bool,
    section: SettingsSection,
    api_key: String,
    steam_dir: String,
    /// The Steam folder found without an override.
    detected_steam: Option<PathBuf>,
    sync: SyncDraft,
    transfer: crate::transfer_ui::TransferDraft,
    error: Option<String>,
}

/// The tab shown in the Shortcuts tab's side panel.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SideTab {
    Art,
    Saves,
}

pub struct SteamShelveApp {
    ctx: egui::Context,
    worker: Worker,
    rx: Receiver<Msg>,
    settings: Settings,
    has_api_key: bool,
    steam: Result<SteamState, String>,
    steam_running: Option<bool>,
    /// Set while waiting for Steam to exit.
    after_close: Option<AfterClose>,
    rows: Vec<Row>,
    /// Scans not yet finished.
    scanning: usize,
    discovery: Option<crate::discovery_ui::Discovery>,
    search: String,
    /// Shown categories, indexed by [`Category::index`].
    shown: [bool; 4],
    show_excluded: bool,
    group_by: GroupBy,
    sort_key: SortKey,
    sort_ascending: bool,
    /// Keys of collapsed groups.
    collapsed: HashSet<String>,
    import: ImportState,
    settings_draft: Option<SettingsDraft>,
    /// The game shown full-window in the touch layout.
    game_page: Option<touch::GamePage>,
    /// The touch dialog of the Import tab that is open.
    import_sheet: Option<touch::ImportSheet>,
    error: Option<String>,
    /// A message shown in a dialog until dismissed.
    info: Option<String>,
    tab: Tab,
    manager: Manager,
    /// `(done, total)` while names are being checked on SteamGridDB.
    checking: Option<(usize, usize)>,
    /// SteamGridDB with the configured API key; `None` without a key.
    source: Option<Arc<SteamGridDb>>,
    art_panel: Option<ArtPanel>,
    thumbs: Thumbs,
    /// Shows the Import tab as cards.
    grid_view: bool,
    /// Portrait lookups by search name; `None` while running.
    previews: HashMap<String, Option<Preview>>,
    previews_running: usize,
    /// The quit dialog for unsaved Shortcuts tab changes is open.
    confirm_quit: bool,
    /// The user chose to quit without saving.
    quit_anyway: bool,
    /// Apply art jobs that have not finished.
    replacing: usize,
    /// The save sync store; `None` when sync is off or not set up.
    sync_setup: Option<Arc<SyncSetup>>,
    /// Why the store could not be opened.
    sync_error: Option<String>,
    sync_view: SyncView,
    saves_panel: Option<SavesPanel>,
    side_tab: SideTab,
    /// The save list; `None` until loaded.
    manifest: Option<Arc<Manifest>>,
    manifest_error: Option<String>,
    manifest_updating: bool,
    /// The program path the save sync wrapper uses.
    program: String,
    appimage: Option<steamshelve_core::appimage::Installation>,
    install_dialog: Option<crate::install_ui::Install>,
    /// When `sync_view.playing` was last read.
    playing_checked: std::time::Instant,
}

/// The top SteamGridDB match for a name and its first portrait.
pub type Preview = Result<Option<(ArtGame, Option<ArtImage>)>, String>;

/// Time between reads of which synced games are being played.
const PLAYING_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// Portrait lookups running at once.
const MAX_PREVIEWS: usize = 4;

/// Returns SteamGridDB with the configured API key, or `None` without a key.
fn art_source() -> Option<Arc<SteamGridDb>> {
    config::api_key()
        .ok()
        .flatten()
        .map(|key| Arc::new(SteamGridDb::new(key)))
}

/// Returns the files in the art slots of `app_id`, indexed by [`ArtKind::index`].
fn slot_files(grid: &Path, app_id: u32) -> [Option<PathBuf>; 5] {
    ArtKind::ALL.map(|kind| art::slot_file(grid, app_id, kind))
}

impl SteamShelveApp {
    pub fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::channel();
        let worker = Worker::new(tx, ctx.clone());
        worker.watch_steam();
        let (settings, error) = match config::load_settings() {
            Ok(settings) => (settings, None),
            Err(err) => (Settings::default(), Some(err.to_string())),
        };
        let source = art_source();
        let appimage = steamshelve_core::appimage::Installation::current();
        let install_dialog = appimage
            .as_ref()
            .filter(|i| i.should_prompt(settings.appimage_install_dismissed))
            .cloned()
            .map(crate::install_ui::Install::new);
        let mut app = Self {
            ctx,
            worker,
            rx,
            has_api_key: source.is_some(),
            source,
            art_panel: None,
            thumbs: Thumbs::new(),
            grid_view: false,
            previews: HashMap::new(),
            previews_running: 0,
            confirm_quit: false,
            quit_anyway: false,
            replacing: 0,
            sync_setup: None,
            sync_error: None,
            sync_view: SyncView::default(),
            saves_panel: None,
            side_tab: SideTab::Art,
            manifest: None,
            manifest_error: None,
            manifest_updating: false,
            program: crate::run::program(),
            appimage,
            install_dialog,
            playing_checked: std::time::Instant::now() - PLAYING_POLL_INTERVAL,
            steam: SteamState::load(&settings, None),
            settings,
            steam_running: None,
            after_close: None,
            rows: Vec::new(),
            scanning: 0,
            discovery: None,
            search: String::new(),
            shown: [true, false, true, false],
            show_excluded: false,
            group_by: GroupBy::Status,
            sort_key: SortKey::Name,
            sort_ascending: true,
            collapsed: HashSet::new(),
            import: ImportState::Idle,
            settings_draft: None,
            game_page: None,
            import_sheet: None,
            error,
            info: None,
            tab: Tab::Import,
            manager: Manager::new(),
            checking: None,
        };
        app.manager.set_presets(app.settings.presets());
        app.reload_manager();
        let fixed = app.manager.fix_wrappers(&app.program);
        if fixed > 0 {
            app.info = Some(format!(
                "Synced shortcuts with an old path: {fixed}. Save the fix in the Shortcuts tab."
            ));
        }
        app.open_sync();
        app.load_manifest(false);
        for folder in app.settings.scan_folders.clone() {
            app.start_scan(folder);
        }
        app
    }

    fn busy(&self) -> bool {
        matches!(self.import, ImportState::Running(_))
    }

    fn start_scan(&mut self, folder: PathBuf) {
        self.scanning += 1;
        self.worker.spawn(move |_| {
            let games = scan::scan_folders(std::slice::from_ref(&folder));
            Some(Msg::Scanned { folder, games })
        });
    }

    fn save_settings(&mut self) {
        if let Err(err) = config::save_settings(&self.settings) {
            self.error = Some(err.to_string());
        }
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::AppImageInstalled(result) => match result {
                Ok(link) => {
                    self.program = link.display().to_string();
                    self.manager.fix_wrappers(&self.program);
                    if let Some(installation) = &mut self.appimage {
                        installation.source.clone_from(&installation.image);
                    }
                    self.install_dialog = None;
                    self.settings.appimage_install_dismissed = true;
                    self.save_settings();
                }
                Err(error) => {
                    if let Some(dialog) = &mut self.install_dialog {
                        dialog.working = false;
                        dialog.error = Some(error);
                    }
                }
            },
            Msg::SteamRunning(running) => {
                let closed = self.steam_running == Some(true) && !running;
                self.steam_running = Some(running);
                if closed {
                    self.steam_closed();
                }
            }
            Msg::GameDiscovery(job, result) => {
                let Some(discovery) = &mut self.discovery else {
                    return;
                };
                if !Arc::ptr_eq(&job, &discovery.cancel) {
                    return;
                }
                match result {
                    crate::discovery_ui::Result::Locations(locations) => {
                        discovery.locations(locations)
                    }
                    crate::discovery_ui::Result::Folder(folder) => discovery.folder(folder),
                    crate::discovery_ui::Result::Games(report) => {
                        self.discovery = None;
                        let mut count = 0;
                        for (folder, mut games) in report.libraries {
                            let folder = self
                                .settings
                                .scan_folders
                                .iter()
                                .find(|p| plan::path_key(p) == plan::path_key(&folder))
                                .cloned()
                                .unwrap_or(folder);
                            if games.is_empty() {
                                continue;
                            }
                            count += games.len();
                            if !self
                                .settings
                                .scan_folders
                                .iter()
                                .any(|p| plan::path_key(p) == plan::path_key(&folder))
                            {
                                self.settings.scan_folders.push(folder.clone());
                            }
                            games.retain(|g| {
                                !self.rows.iter().any(|r| {
                                    r.game_dir.as_ref().is_some_and(|p| {
                                        plan::path_key(p) == plan::path_key(&g.dir)
                                    })
                                })
                            });
                            games.extend(
                                self.rows
                                    .iter()
                                    .filter(|r| r.folder.as_ref() == Some(&folder))
                                    .filter_map(|r| {
                                        Some(FoundGame {
                                            name: r.name.clone(),
                                            dir: r.game_dir.clone()?,
                                            exes: r.exes.clone(),
                                        })
                                    }),
                            );
                            self.merge_scan(&folder, games);
                        }
                        self.save_settings();
                        self.manager.update_candidates(&self.found_games());
                        self.info = Some(if report.limited {
                            format!(
                                "Scan limit reached. Found {count} games. Scan smaller folders to find more."
                            )
                        } else {
                            format!("Found {count} games. Review them in Import.")
                        });
                    }
                }
            }
            Msg::PickedFolders(folders) => {
                for folder in folders {
                    if !self
                        .settings
                        .scan_folders
                        .iter()
                        .any(|p| plan::path_key(p) == plan::path_key(&folder))
                    {
                        self.settings.scan_folders.push(folder.clone());
                        self.start_scan(folder);
                    }
                }
                self.save_settings();
            }
            Msg::PickedFiles(files) => {
                let files: Vec<_> = files
                    .into_iter()
                    .map(|p| dunce::canonicalize(&p).unwrap_or(p))
                    .collect();
                let picked = config::Exclusions::new(&files);
                for exe in files {
                    if self.rows.iter().any(|r| r.exe == exe) {
                        continue;
                    }
                    self.rows.push(Row {
                        folder: None,
                        game_dir: None,
                        exes: vec![exe.clone()],
                        name: plan::default_name(&exe),
                        exe,
                        checked: false,
                        excluded: false,
                        touched: false,
                        status: Status::New,
                        warnings: Vec::new(),
                        title: None,
                        sorted_name: String::new(),
                        art: None,
                    });
                }
                self.refresh_statuses();
                if self
                    .rows
                    .iter()
                    .any(|r| r.excluded && picked.contains_any(&r.exes))
                {
                    self.show_excluded = true;
                }
            }
            Msg::PickedExe { key, app_id, exe } => self.manager.set_exe(&key, app_id, exe),
            Msg::TitleChecked { exe, name, result } => {
                if let Some((done, total)) = &mut self.checking {
                    *done += 1;
                    if done >= total {
                        self.checking = None;
                    }
                }
                if let Some(row) = self.rows.iter_mut().find(|r| r.exe == exe) {
                    let check = TitleCheck::new(&name, result);
                    row.title = Some((name, check));
                }
            }
            Msg::ArtFetched {
                key,
                app_id,
                result,
            } => {
                self.manager.art_fetched(&key, app_id, result);
                if let Some((done, total)) = self.manager.fetching
                    && done >= total
                {
                    self.manager.fetching = None;
                }
            }
            Msg::PickedSteamDir(dir) => {
                if let Some(draft) = &mut self.settings_draft {
                    draft.steam_dir = dir.display().to_string();
                }
            }
            Msg::Scanned { folder, games } => {
                self.scanning = self.scanning.saturating_sub(1);
                if self
                    .settings
                    .scan_folders
                    .iter()
                    .any(|p| plan::path_key(p) == plan::path_key(&folder))
                {
                    self.merge_scan(&folder, games);
                }
                let games = self.found_games();
                self.manager.update_candidates(&games);
            }
            Msg::ArtMatches { request, result } => {
                if let Some(panel) = &mut self.art_panel {
                    panel.matches_found(request, result, self.source.as_ref(), &self.worker);
                }
            }
            Msg::ArtImages {
                request,
                kind,
                result,
            } => {
                if let Some(panel) = &mut self.art_panel {
                    panel.images_found(request, kind, result);
                }
            }
            Msg::Thumb { key, result } => self.thumbs.loaded(&self.ctx, key, result),
            Msg::Preview { name, result } => {
                self.previews_running = self.previews_running.saturating_sub(1);
                self.previews.insert(name, Some(result));
            }
            Msg::ArtReplaced {
                key,
                app_id,
                result,
            } => {
                self.replacing = self.replacing.saturating_sub(1);
                self.manager
                    .art_replaced(&key, app_id, result.as_ref().ok());
                let target = Target::Shortcut {
                    key: key.clone(),
                    app_id,
                };
                if let Ok(steam) = &self.steam {
                    let current = slot_files(&steam.grid(), app_id);
                    for path in current.iter().flatten() {
                        self.thumbs.forget(&file_key(path));
                    }
                    if let Some(panel) = &mut self.art_panel
                        && panel.target == target
                    {
                        for path in panel.current_files() {
                            self.thumbs.forget(&file_key(path));
                        }
                        panel.applied(current, replace_summary(&result));
                    }
                }
            }
            Msg::Progress(text) => {
                if self.busy() {
                    self.import = ImportState::Running(text);
                }
            }
            Msg::SteamShelveAdded(result) => {
                self.import = ImportState::Idle;
                self.reload_and_report();
                match result {
                    Ok(true) => {
                        self.info = Some("SteamShelve added. Start Steam to open it.".into())
                    }
                    Ok(false) => self.info = Some("SteamShelve is already in Steam.".into()),
                    Err(error) => self.error = Some(error),
                }
            }
            Msg::SteamShelveArtApplied(result) => {
                self.import = ImportState::Idle;
                self.thumbs = Thumbs::new();
                self.reload_and_report();
                match result {
                    Ok(()) => self.info = Some("Art applied. Restart Steam to see it.".into()),
                    Err(error) => self.error = Some(error),
                }
            }
            Msg::Imported(result) => {
                self.import = ImportState::Done(result);
                self.reload_and_report();
            }
            Msg::SyncChecked { id, result } => {
                self.sync_view.busy.remove(&id);
                self.sync_view.checks.insert(id, result);
            }
            Msg::SyncDone {
                id,
                what,
                result,
                check,
            } => {
                let (level, text) = match &result {
                    Ok(Outcome::Conflict) => (Level::Warning, format!("{what}: conflict")),
                    Ok(outcome) => (Level::Info, format!("{what}: {}", outcome_text(*outcome))),
                    Err(err) => (Level::Error, format!("{what} failed: {err}")),
                };
                run::log(level, Some(&id), &text);
                self.sync_view.log.reload();
                self.reload_local_games();
                if let Some(panel) = &mut self.saves_panel
                    && panel.job.as_deref() == Some(id.as_str())
                {
                    panel.job = None;
                    panel.working = None;
                    panel.refresh();
                    if result.is_ok() {
                        panel.picked = None;
                    }
                    panel.message = Some(match &result {
                        Ok(outcome) => (format!("{what}: {}", outcome_text(*outcome)), GREEN),
                        Err(err) => (format!("{what} failed: {err}"), RED),
                    });
                }
                match check {
                    Some(check) => {
                        self.sync_view.busy.remove(&id);
                        self.sync_view.checks.insert(id, Ok(check));
                    }
                    None => self.check_games(vec![id], false),
                }
            }
            Msg::SyncEnabled {
                key,
                app_id,
                id,
                result,
            } => {
                self.reload_local_games();
                if let Some(panel) = &mut self.saves_panel
                    && panel.key == key
                    && panel.app_id == app_id
                {
                    panel.working = None;
                    panel.refresh();
                    if result.is_ok() {
                        panel.picked = None;
                    }
                    panel.message = Some(match &result {
                        Ok(outcome) => (
                            format!(
                                "Sync is on: {}. Save to write it to Steam.",
                                outcome_text(*outcome)
                            ),
                            GREEN,
                        ),
                        Err(err) => (format!("Turning on sync failed: {err}"), RED),
                    });
                }
                if self.sync_view.local.contains_key(&id) {
                    self.manager
                        .set_sync(&key, app_id, &self.program, Some(&id));
                    self.check_games(vec![id], false);
                }
            }
            Msg::SaveFolderChanged {
                key,
                app_id,
                id,
                result,
            } => {
                self.sync_view.busy.remove(&id);
                if let Some(panel) = &mut self.saves_panel
                    && panel.is_for(&key, app_id)
                {
                    panel.working = None;
                    panel.message = Some(match &result {
                        Ok(()) => ("Save folder changed.".into(), GREEN),
                        Err(err) => (format!("Cannot change the save folder: {err}"), RED),
                    });
                    if result.is_ok() {
                        panel.picked = None;
                        panel.refresh();
                    }
                }
                if result.is_ok() {
                    self.sync_view.checks.remove(&id);
                    self.reload_local_games();
                    self.check_games(vec![id], false);
                }
            }
            Msg::CloudGames {
                key,
                app_id,
                result,
            } => {
                if let Some(panel) = &mut self.saves_panel
                    && panel.is_for(&key, app_id)
                {
                    panel.cloud_games = Some(result);
                    panel.cloud_loading = false;
                }
            }
            Msg::Revisions { id, result } => {
                if let Some(panel) = &mut self.saves_panel {
                    panel.revisions = Some((id, result));
                }
            }
            Msg::Manifest(result) => {
                self.manifest_updating = false;
                match result {
                    Ok(Some(manifest)) => {
                        self.manifest = Some(manifest);
                        self.manifest_error = None;
                    }
                    Ok(None) => self.manifest_error = Some("not downloaded".into()),
                    Err(err) => self.manifest_error = Some(err),
                }
            }
            Msg::PickedSaveFolder { key, app_id, dir } => {
                if let Some(panel) = &mut self.saves_panel
                    && panel.key == key
                    && panel.app_id == app_id
                {
                    panel.picked = Some(dir);
                }
            }
            Msg::SavesDiscovered {
                key,
                app_id,
                scan_id,
                report,
            } => {
                if let Some(panel) = &mut self.saves_panel
                    && panel.is_for(&key, app_id)
                {
                    panel.discovery.finished(scan_id, report);
                }
            }
            Msg::PickedRclone(path) => {
                if let Some(draft) = &mut self.settings_draft {
                    draft.sync.picked_rclone(path);
                }
            }
            Msg::Transfer(message) => {
                if let Some(draft) = &mut self.settings_draft {
                    if let crate::transfer_ui::Message::Installed(Ok(path)) = &message {
                        draft.sync.picked_rclone(path.clone());
                    }
                    if let Some(settings) = draft.transfer.finished(message) {
                        draft.api_key = settings.api_key.unwrap_or_default();
                        draft.sync = SyncDraft::new(&settings.sync);
                        draft.error = None;
                    }
                }
            }
            Msg::RcloneInstalled(result) => {
                if let Some(draft) = &mut self.settings_draft {
                    draft.sync.installed(result);
                }
            }
            Msg::SetupLookedUp(lookup) => {
                if let Some(draft) = &mut self.settings_draft {
                    draft.sync.looked_up(lookup);
                }
            }
            Msg::SetupTested { key, result } => {
                if let Some(draft) = &mut self.settings_draft {
                    draft.sync.tested(key, result);
                }
            }
            Msg::PickedSyncFolder(dir) => {
                if let Some(draft) = &mut self.settings_draft {
                    draft.sync.folder = dir.display().to_string();
                }
            }
            Msg::RemoteCreated(result) => {
                if let Some(draft) = &mut self.settings_draft {
                    draft.sync.signed_in(result);
                }
            }
            Msg::RemoteUpdated(result) => {
                if let Ok(name) = &result
                    && self.settings.sync.remote.as_deref() == Some(name.as_str())
                {
                    self.open_sync();
                }
                if let Some(draft) = &mut self.settings_draft {
                    draft
                        .sync
                        .signed_in(result.map_err(|e| format!("{e}. The account is unchanged.")));
                }
            }
        }
    }

    /// Opens the store set in the settings, loads the games synced here and checks them.
    /// Queued uploads are retried.
    fn open_sync(&mut self) {
        self.sync_view = SyncView::default();
        self.sync_setup = None;
        self.sync_error = None;
        if self.settings.sync.store.is_none() {
            return;
        }
        match SyncSetup::new(&self.settings.sync) {
            Ok(setup) => self.sync_setup = Some(Arc::new(setup)),
            Err(err) => {
                self.sync_error = Some(err.to_string());
                return;
            }
        }
        self.reload_local_games();
        self.sync_view.log.reload();
        let ids: Vec<String> = self.sync_view.local.keys().cloned().collect();
        self.check_games(ids, true);
    }

    /// Reads the games synced on this device.
    fn reload_local_games(&mut self) {
        let Some(setup) = &self.sync_setup else {
            return;
        };
        match setup.syncer().local_games() {
            Ok(games) => {
                self.sync_view.local = games.into_iter().map(|g| (g.sync_id.clone(), g)).collect();
            }
            Err(err) => self.sync_error = Some(err.to_string()),
        }
    }

    /// Checks `ids` in the background. With `upload_queued`, uploads the games whose
    /// local saves changed.
    fn check_games(&mut self, ids: Vec<String>, upload_queued: bool) {
        let Some(setup) = self.sync_setup.clone() else {
            return;
        };
        self.sync_view.busy.extend(ids.iter().cloned());
        self.worker.spawn(move |worker| {
            let syncer = setup.syncer();
            parallel_map(&ids, |id| {
                let result = if upload_queued {
                    syncer.check_and_upload(id).map(|(uploaded, check)| {
                        if let Some(revision) = uploaded {
                            let text = format!("queued upload: uploaded revision {revision}");
                            run::log(Level::Info, Some(id), &text);
                        }
                        check
                    })
                } else {
                    syncer.check(id)
                };
                let result = result.map_err(|e| e.to_string());
                worker.send(Msg::SyncChecked {
                    id: id.clone(),
                    result,
                });
            });
            None
        });
    }

    /// Syncs `ids` in the background.
    fn sync_games(&mut self, ids: Vec<String>) {
        let Some(setup) = self.sync_setup.clone() else {
            return;
        };
        self.sync_view.busy.extend(ids.iter().cloned());
        self.worker.spawn(move |worker| {
            let syncer = setup.syncer();
            parallel_map(&ids, |id| {
                let (result, check) = match syncer.sync_checked(id) {
                    Ok((outcome, check)) => (Ok(outcome), Some(check)),
                    Err(err) => (Err(err.to_string()), None),
                };
                worker.send(Msg::SyncDone {
                    id: id.clone(),
                    what: "Sync".to_owned(),
                    result,
                    check,
                });
            });
            None
        });
    }

    /// Loads the save list in the background, first downloading it when it is missing,
    /// older than a day, or `force` is set.
    fn load_manifest(&mut self, force: bool) {
        let Some(data_dir) = steamshelve_core::sync::data_dir() else {
            return;
        };
        self.manifest_updating = true;
        self.worker.spawn(move |_| {
            let updated = saves::update(&data_dir, force).map_err(|e| e.to_string());
            let loaded = saves::load(&data_dir).map_err(|e| e.to_string());
            let result = match (loaded, updated) {
                (Ok(Some(m)), _) => Ok(Some(Arc::new(m))),
                (Ok(None), Err(err)) | (Err(err), _) => Err(err),
                (Ok(None), Ok(_)) => Ok(None),
            };
            Some(Msg::Manifest(result))
        });
    }

    /// Does what the Saves panel asked for.
    fn handle_saves(&mut self, action: SavesAction) {
        let Some(panel) = &mut self.saves_panel else {
            return;
        };
        let (key, app_id) = (panel.key.clone(), panel.app_id);
        let setup = self.sync_setup.clone();
        match action {
            SavesAction::Close => {
                self.saves_panel = None;
                self.art_panel = None;
            }
            SavesAction::OpenLog => self.sync_view.log.show(),
            SavesAction::Browse(start) => self.worker.spawn(move |_| {
                rfd::FileDialog::new()
                    .set_directory(start)
                    .pick_folder()
                    .map(|dir| Msg::PickedSaveFolder { key, app_id, dir })
            }),
            SavesAction::Discover {
                folders,
                names,
                since,
                cancel,
                scan_id,
            } => {
                self.worker.spawn(move |_| {
                    let report = saves::discovery::scan(&folders, &names, since, &cancel);
                    Some(Msg::SavesDiscovered {
                        key,
                        app_id,
                        scan_id,
                        report,
                    })
                });
            }
            SavesAction::LoadCloudGames => {
                let Some(setup) = setup else { return };
                if let Some(panel) = &mut self.saves_panel {
                    panel.cloud_loading = true;
                }
                self.worker.spawn(move |_| {
                    let result = setup.syncer().cloud_games().map_err(|e| e.to_string());
                    Some(Msg::CloudGames {
                        key,
                        app_id,
                        result,
                    })
                });
            }
            SavesAction::LoadRevisions(id) => {
                let Some(setup) = setup else { return };
                self.worker.spawn(move |_| {
                    let result = setup.syncer().revisions(&id).map_err(|e| e.to_string());
                    Some(Msg::Revisions { id, result })
                });
            }
            SavesAction::TurnOn {
                sync_id,
                info,
                local_paths,
                keep,
            } => {
                let Some(setup) = setup else { return };
                panel.working = Some("Turning on sync…".into());
                panel.message = None;
                self.worker.spawn(move |_| {
                    let syncer = setup.syncer();
                    let result = syncer
                        .enable(&sync_id, &info, local_paths, Some(app_id))
                        .and_then(|_| match syncer.sync(&sync_id)? {
                            Outcome::Conflict => syncer.resolve(&sync_id, keep),
                            outcome => Ok(outcome),
                        })
                        .map_err(|e| e.to_string());
                    Some(Msg::SyncEnabled {
                        key,
                        app_id,
                        id: sync_id,
                        result,
                    })
                });
            }
            SavesAction::TurnOff(id) => {
                let Some(setup) = setup else { return };
                match setup.syncer().disable(&id) {
                    Ok(()) => {
                        self.manager.set_sync(&key, app_id, &self.program, None);
                        panel.message =
                            Some(("Sync is off. Save to write it to Steam.".into(), GREEN));
                        panel.refresh();
                        self.sync_view.local.remove(&id);
                        self.sync_view.checks.remove(&id);
                    }
                    Err(err) => panel.message = Some((err.to_string(), RED)),
                }
            }
            SavesAction::ChangeFolder(id, folder) => {
                let Some(setup) = setup else { return };
                panel.working = Some("Changing the save folder…".into());
                panel.message = None;
                self.sync_view.busy.insert(id.clone());
                self.worker.spawn(move |_| {
                    let result = setup
                        .syncer()
                        .set_save_paths(&id, vec![folder])
                        .map(|_| ())
                        .map_err(|e| e.to_string());
                    Some(Msg::SaveFolderChanged {
                        key,
                        app_id,
                        id,
                        result,
                    })
                });
            }
            SavesAction::AddWrapper(id) => {
                self.manager
                    .set_sync(&key, app_id, &self.program, Some(&id));
                panel.message = Some(("Save to write it to Steam.".into(), GREEN));
            }
            SavesAction::SyncNow(id) => {
                panel.working = Some("Syncing…".into());
                panel.job = Some(id.clone());
                panel.message = None;
                self.sync_games(vec![id]);
            }
            SavesAction::Resolve(id, side) => {
                let Some(setup) = setup else { return };
                panel.working = Some("Resolving the conflict…".into());
                panel.job = Some(id.clone());
                panel.message = None;
                self.sync_view.busy.insert(id.clone());
                self.worker.spawn(move |_| {
                    let result = setup.syncer().resolve(&id, side).map_err(|e| e.to_string());
                    let what = match side {
                        Side::Local => "Kept this device's saves",
                        Side::Cloud => "Used the cloud saves",
                    };
                    Some(Msg::SyncDone {
                        id,
                        what: what.into(),
                        result,
                        check: None,
                    })
                });
            }
            SavesAction::RestoreBackup(id, path) => {
                let Some(setup) = setup else { return };
                panel.working = Some("Restoring…".into());
                panel.job = Some(id.clone());
                panel.message = None;
                self.sync_view.busy.insert(id.clone());
                self.worker.spawn(move |_| {
                    let result = setup
                        .syncer()
                        .restore_backup(&id, &path)
                        .map_err(|e| e.to_string());
                    Some(Msg::SyncDone {
                        id,
                        what: "Restore".into(),
                        result,
                        check: None,
                    })
                });
            }
            SavesAction::RestoreRevision(id, revision) => {
                let Some(setup) = setup else { return };
                panel.working = Some(format!("Restoring revision {revision}…"));
                panel.job = Some(id.clone());
                panel.message = None;
                self.sync_view.busy.insert(id.clone());
                self.worker.spawn(move |_| {
                    let result = setup
                        .syncer()
                        .restore_revision(&id, revision)
                        .map_err(|e| e.to_string());
                    Some(Msg::SyncDone {
                        id,
                        what: format!("Restore of revision {revision}"),
                        result,
                        check: None,
                    })
                });
            }
        }
    }

    /// Replaces the rows of `folder` with `games`, keeping the user's name, executable
    /// and checkbox choices for games that were already listed.
    fn merge_scan(&mut self, folder: &Path, games: Vec<FoundGame>) {
        let old: Vec<Row> = self
            .rows
            .extract_if(.., |r| r.folder.as_deref() == Some(folder))
            .collect();
        let selected: Vec<PathBuf> = match &self.steam {
            Ok(steam) => plan::build_scan_plan(&games, false, &steam.context())
                .items
                .into_iter()
                .map(|i| i.exe)
                .collect(),
            Err(_) => games
                .iter()
                .map(|g| g.exes.first().unwrap_or(&g.dir).clone())
                .collect(),
        };
        let listed = config::Exclusions::new(
            &self
                .rows
                .iter()
                .flat_map(|r| r.exes.clone())
                .collect::<Vec<_>>(),
        );
        for (game, exe) in games.into_iter().zip(selected) {
            if listed.contains_any(&game.exes) {
                continue;
            }
            let mut row = Row {
                folder: Some(folder.to_path_buf()),
                game_dir: Some(game.dir.clone()),
                name: game.name,
                exe,
                exes: game.exes,
                checked: false,
                excluded: false,
                touched: false,
                status: Status::New,
                warnings: Vec::new(),
                title: None,
                sorted_name: String::new(),
                art: None,
            };
            if let Some(prev) = old.iter().find(|r| r.game_dir == row.game_dir) {
                row.name.clone_from(&prev.name);
                row.checked = prev.checked;
                row.touched = prev.touched;
                if row.exes.contains(&prev.exe) {
                    row.exe.clone_from(&prev.exe);
                }
                row.title.clone_from(&prev.title);
                row.sorted_name.clone_from(&prev.sorted_name);
                row.art.clone_from(&prev.art);
            }
            self.rows.push(row);
        }
        self.refresh_statuses();
    }

    fn toggle_excluded(&mut self, i: usize) {
        let row = &self.rows[i];
        let mut settings = self.settings.clone();
        if row.excluded {
            settings.set_excluded_exes(&row.exes, false);
        } else {
            settings.set_excluded(&row.exe, true);
        }
        match config::save_settings(&settings) {
            Ok(_) => {
                self.settings = settings;
                self.refresh_statuses();
            }
            Err(err) => self.error = Some(err.to_string()),
        }
    }

    /// Recomputes every row's status against the current Steam state.
    fn refresh_statuses(&mut self) {
        let exclusions = self.settings.exclusions();
        for row in &mut self.rows {
            row.excluded = exclusions.contains_any(&row.exes);
            if row.excluded {
                row.checked = false;
            }
        }
        let Ok(steam) = &self.steam else {
            return;
        };
        let candidates: Vec<Candidate> = self
            .rows
            .iter()
            .map(|r| Candidate {
                exe: r.exe.clone(),
                name: Some(r.name.clone()),
                search: None,
                allow_steam_game: r.checked,
                art: None,
            })
            .collect();
        let plan = plan::build_plan(&candidates, &steam.context());
        for (row, item) in self.rows.iter_mut().zip(plan.items) {
            if row.sorted_name.is_empty() {
                row.sorted_name.clone_from(&row.name);
            }
            if row.exes.is_empty() {
                row.status = Status::NoExecutable;
                row.warnings.clear();
            } else {
                row.status = item.status;
                row.warnings = item.warnings;
            }
            if !row.can_check() {
                row.checked = false;
            } else if !row.touched {
                row.checked = row.status.is_new();
            }
        }
    }

    /// Reloads the Steam state and the Shortcuts tab, keeping staged edits. Returns the
    /// number of staged shortcuts that are gone.
    /// Reloads Steam's state and tells the user about staged edits that were dropped.
    fn reload_and_report(&mut self) {
        let dropped = self.reload_steam();
        if dropped > 0 {
            self.info = Some(format!(
                "Changes to {} were dropped: they are no longer in Steam.",
                table::count(dropped, "shortcut")
            ));
        }
    }

    fn reload_steam(&mut self) -> usize {
        let user = self.steam.as_ref().ok().map(SteamState::account_id);
        self.steam = SteamState::load(&self.settings, user);
        self.refresh_statuses();
        self.reload_manager()
    }

    /// Rebuilds the Shortcuts tab from the loaded Steam state, keeping staged edits.
    /// Returns the number of staged shortcuts that are gone.
    fn reload_manager(&mut self) -> usize {
        let games = self.found_games();
        match &self.steam {
            Ok(steam) => {
                let grid = steam.grid();
                self.manager
                    .load(&steam.shortcuts, steam.bytes.clone(), &games, &grid)
            }
            Err(_) => {
                self.manager
                    .load(&ShortcutsFile::default(), Vec::new(), &games, Path::new(""))
            }
        }
    }

    /// Reloads shortcuts.vdf, which Steam may have written on exit, and runs a save or an
    /// import that waited for Steam to close.
    fn steam_closed(&mut self) {
        let dropped = self.reload_steam();
        let lost = (dropped > 0).then(|| {
            format!(
                "Changes to {} were dropped: they are no longer in Steam.",
                table::count(dropped, "shortcut")
            )
        });
        match (self.after_close.take(), lost) {
            (Some(AfterClose::Save { .. }), Some(lost)) => {
                self.error = Some(format!(
                    "{lost}\nNothing was saved. Check the changes and save again."
                ));
            }
            (Some(AfterClose::Save { delete_art }), None) if self.manager.pending() > 0 => {
                self.handle_manager(Action::Save { delete_art });
            }
            (Some(AfterClose::Save { .. }), None) => {}
            (Some(AfterClose::Import), lost) if self.manager.pending() > 0 => {
                let lost = lost.map(|l| format!("{l}\n")).unwrap_or_default();
                self.info = Some(format!(
                    "{lost}Nothing was imported: save or discard the changes in the Shortcuts tab first."
                ));
            }
            (Some(AfterClose::Import), lost) => {
                if let Some(lost) = lost {
                    self.info = Some(lost);
                }
                self.start_import();
            }
            (None, Some(lost)) => self.info = Some(lost),
            (None, None) => {}
        }
    }

    /// Asks Steam to exit and runs `then` once it has closed.
    fn close_steam_then(&mut self, then: AfterClose) {
        let Ok(steam) = &self.steam else {
            return;
        };
        match steam::request_shutdown(&steam.root) {
            Ok(()) => self.after_close = Some(then),
            Err(err) => self.error = Some(format!("Cannot close Steam: {err}")),
        }
    }

    /// Returns true when Steam running is the only reason the shortcuts file cannot be
    /// written now.
    fn can_close_steam(&self) -> bool {
        self.steam.is_ok()
            && !self.busy()
            && self.after_close.is_none()
            && self.steam_running == Some(true)
    }

    /// Returns the scanned games and picked executables, for relink matches.
    fn found_games(&self) -> Vec<FoundGame> {
        self.rows
            .iter()
            .filter(|r| !r.exes.is_empty())
            .map(|r| FoundGame {
                name: r
                    .game_dir
                    .as_deref()
                    .and_then(|d| d.file_name())
                    .map_or_else(|| r.name.clone(), |n| n.to_string_lossy().into_owned()),
                dir: r
                    .game_dir
                    .clone()
                    .or_else(|| r.exe.parent().map(Path::to_path_buf))
                    .unwrap_or_default(),
                exes: r.exes.clone(),
            })
            .collect()
    }

    /// Returns why the shortcuts file cannot be written now, if it cannot.
    fn write_block(&self) -> Option<&'static str> {
        if self.steam.is_err() {
            Some("No Steam install found")
        } else if self.busy() {
            Some("An import is running")
        } else if self.after_close.is_some() {
            Some("Waiting for Steam to close")
        } else if self.steam_running != Some(false) {
            Some("Close Steam first")
        } else {
            None
        }
    }

    fn handle_manager(&mut self, action: Action) {
        if let Action::SavePresets(presets) = action {
            self.settings.presets = Some(presets.clone());
            self.save_settings();
            self.manager.set_presets(presets);
            return;
        }
        let Ok(steam) = &self.steam else {
            return;
        };
        let path = steam.shortcuts_path();
        match action {
            Action::Save { delete_art } => {
                let edits = self.manager.edits();
                match manage::save_edits(&path, self.manager.loaded(), &edits, delete_art) {
                    Ok(report) => {
                        self.manager.discard();
                        let mut text = format!("Saved {}.", table::count(edits.len(), "change"));
                        if report.deleted_art > 0 {
                            text.push_str(&format!(
                                " Deleted {}.",
                                table::count(report.deleted_art, "art file")
                            ));
                        }
                        for err in &report.art_errors {
                            text.push_str(&format!("\nCannot delete art: {err}"));
                        }
                        if let Some(backup) = report.backup {
                            text.push_str(&format!("\nBackup: {}", backup.display()));
                        }
                        self.info = Some(text);
                        self.reload_steam();
                    }
                    Err(manage::ManageError::Changed) => {
                        let dropped = self.reload_steam();
                        let mut text = "Steam's shortcuts changed since they were loaded. They are reloaded and your changes are kept. Check them and save again."
                            .to_owned();
                        if dropped > 0 {
                            text.push_str(&format!(
                                "\nChanges to {} were dropped: they are no longer in Steam.",
                                table::count(dropped, "shortcut")
                            ));
                        }
                        self.info = Some(text);
                    }
                    Err(err) => self.error = Some(err.to_string()),
                }
            }
            Action::CloseSteamAndSave { delete_art } => {
                self.close_steam_then(AfterClose::Save { delete_art });
            }
            Action::Restore(backup) => match manage::restore(&path, &backup) {
                Ok(undo) => {
                    self.manager.discard();
                    let mut text = "Restored the backup.".to_owned();
                    if let Some(undo) = undo {
                        text.push_str(&format!(
                            "\nThe replaced file is backed up as {}",
                            undo.display()
                        ));
                    }
                    self.info = Some(text);
                    self.manager.backups = None;
                    self.reload_steam();
                }
                Err(err) => self.error = Some(err.to_string()),
            },
            Action::BrowseExe { key, app_id, dir } => self.worker.spawn(move |_| {
                let dialog = rfd::FileDialog::new();
                let dialog = match dir {
                    Some(dir) => dialog.set_directory(dir),
                    None => dialog,
                };
                dialog
                    .pick_file()
                    .map(|exe| Msg::PickedExe { key, app_id, exe })
            }),
            Action::OpenBackups => {
                self.manager.backups = Some(manage::backups(&path).map_err(|e| e.to_string()));
            }
            Action::Refresh => self.reload_and_report(),
            Action::SavePresets(_) => {}
            Action::OpenGame { key, app_id } => {
                self.open_page(Target::Shortcut { key, app_id }, touch::PageTab::Details);
            }
            Action::OpenSaves { key, app_id } if self.settings.touch_layout => {
                self.open_page(Target::Shortcut { key, app_id }, touch::PageTab::Saves);
            }
            Action::OpenArt { key, app_id } if self.settings.touch_layout => {
                self.open_page(Target::Shortcut { key, app_id }, touch::PageTab::Art);
            }
            Action::OpenSaves { key, app_id } => {
                let open = self
                    .saves_panel
                    .as_ref()
                    .is_some_and(|p| p.is_for(&key, app_id));
                if open && self.side_tab == SideTab::Saves {
                    self.saves_panel = None;
                    self.art_panel = None;
                    return;
                }
                if !open {
                    self.saves_panel = Some(SavesPanel::new(key.clone(), app_id));
                }
                if self
                    .art_panel
                    .as_ref()
                    .is_some_and(|p| p.target != Target::Shortcut { key, app_id })
                {
                    self.art_panel = None;
                }
                self.side_tab = SideTab::Saves;
            }
            Action::SyncNow(ids) => self.sync_games(ids),
            Action::OpenArt { key, app_id } => {
                if self
                    .saves_panel
                    .as_ref()
                    .is_some_and(|p| !p.is_for(&key, app_id))
                {
                    self.saves_panel = None;
                }
                let target = Target::Shortcut { key, app_id };
                let open = self.art_panel.as_ref().is_some_and(|p| p.target == target);
                if open && self.side_tab == SideTab::Art {
                    self.art_panel = None;
                    self.saves_panel = None;
                    return;
                }
                self.side_tab = SideTab::Art;
                if !open {
                    self.open_shortcut_art(target);
                }
            }
            Action::FetchArt(wanted) => {
                let Some(api_key) = config::api_key().ok().flatten() else {
                    self.manager.fetching = None;
                    return;
                };
                let grid = steam.grid();
                self.worker.spawn(move |worker| {
                    let source = SteamGridDb::new(api_key);
                    for (key, app_id, name) in wanted {
                        let result = art::fill_missing(&source, &name, app_id, &grid)
                            .map_err(|e| e.to_string());
                        if !worker.send(Msg::ArtFetched {
                            key,
                            app_id,
                            result,
                        }) {
                            break;
                        }
                    }
                    None
                });
            }
        }
    }

    /// Checks the names of the shown new rows on SteamGridDB in the background.
    fn check_names(&mut self) {
        let Some(api_key) = config::api_key().ok().flatten() else {
            return;
        };
        let wanted: Vec<(PathBuf, String)> = self
            .groups()
            .into_iter()
            .flat_map(|g| g.rows)
            .map(|i| &self.rows[i])
            .filter(|r| r.status.is_new())
            .map(|r| (r.exe.clone(), r.name.trim().to_owned()))
            .collect();
        if wanted.is_empty() {
            return;
        }
        self.checking = Some((0, wanted.len()));
        self.worker.spawn(move |worker| {
            let source = SteamGridDb::new(api_key);
            for (exe, name) in wanted {
                let result = art::find_title(&source, &name).map_err(|e| e.to_string());
                if !worker.send(Msg::TitleChecked { exe, name, result }) {
                    break;
                }
            }
            None
        });
    }

    fn select_user(&mut self, index: usize) {
        let user = self
            .steam
            .as_ref()
            .ok()
            .and_then(|s| s.users.get(index))
            .map(|u| u.account_id);
        self.steam = SteamState::load(&self.settings, user);
        self.refresh_statuses();
        self.manager.discard();
        self.reload_manager();
    }

    fn add_to_steam(&mut self) {
        if self.write_block().is_some() || self.manager.pending() > 0 {
            return;
        }
        let Ok(steam) = &self.steam else {
            return;
        };
        let path = steam.shortcuts_path();
        let program = PathBuf::from(&self.program);
        self.import = ImportState::Running("Adding SteamShelve…".into());
        self.worker.spawn(move |_| {
            Some(Msg::SteamShelveAdded(
                steamshelve_core::program::add_to_steam(&path, &program)
                    .map_err(|error| error.to_string()),
            ))
        });
    }

    fn apply_steam_shortcut_art(&mut self) {
        let Ok(steam) = &self.steam else {
            return;
        };
        let path = steam.shortcuts_path();
        let program = PathBuf::from(&self.program);
        self.import = ImportState::Running("Applying SteamShelve art…".into());
        self.worker.spawn(move |_| {
            Some(Msg::SteamShelveArtApplied(
                steamshelve_core::program::apply_shortcut_art(&path, &program)
                    .map_err(|error| error.to_string()),
            ))
        });
    }

    fn start_import(&mut self) {
        let Ok(steam) = &self.steam else {
            return;
        };
        let candidates: Vec<Candidate> = self
            .rows
            .iter()
            .filter(|r| r.will_import())
            .map(|r| Candidate {
                exe: r.exe.clone(),
                name: Some(r.name.trim().to_owned()),
                search: None,
                allow_steam_game: true,
                art: r.art.clone(),
            })
            .collect();
        let plan = plan::build_plan(&candidates, &steam.context());
        let path = steam.shortcuts_path();
        let api_key = config::api_key().ok().flatten();
        self.import = ImportState::Running("Starting…".into());
        self.worker.spawn(move |worker| {
            let source = api_key.map(SteamGridDb::new);
            let result = apply::apply(
                &plan,
                &path,
                source.as_ref().map(|s| s as &dyn ArtSource),
                &mut |progress| {
                    let text = match progress {
                        Progress::Art { index, total, name } => {
                            format!("Fetching art {}/{total}: {name}", index + 1)
                        }
                        Progress::Writing => "Writing shortcuts…".into(),
                    };
                    worker.send(Msg::Progress(text));
                },
            );
            Some(Msg::Imported(result.map_err(|e| e.to_string())))
        });
    }

    /// Shows art for the current tab. Closes it when its target is gone.
    fn art_side_panel(&mut self, ui: &mut egui::Ui) {
        let Some(panel) = &self.art_panel else {
            return;
        };
        let info = match &panel.target {
            Target::Import(key) if self.tab == Tab::Import => self
                .rows
                .iter()
                .find(|r| r.key() == key)
                .map(|r| (r.name.trim().to_owned(), r.exe.display().to_string())),
            Target::Shortcut { key, app_id } if self.tab == Tab::Shortcuts => {
                self.manager.row_info(key, *app_id)
            }
            _ => return,
        };
        let Some((name, detail)) = info else {
            self.art_panel = None;
            return;
        };
        let mut action = None;
        let max = (ui.available_width() - LIST_MIN_WIDTH).max(PANEL_MIN_WIDTH);
        let mut content = |ui: &mut egui::Ui| {
            if let Some(panel) = &mut self.art_panel {
                action = panel.ui(
                    ui,
                    &name,
                    &detail,
                    &mut self.thumbs,
                    self.source.as_ref(),
                    &self.worker,
                );
            }
        };
        if self.settings.touch_layout {
            egui::CentralPanel::default().show(ui, content);
        } else {
            egui::Panel::right("art-panel")
                .default_size(420.0)
                .size_range(PANEL_MIN_WIDTH..=max)
                .resizable(true)
                .show(ui, &mut content);
        }
        self.finish_art_panel(action);
    }

    /// Stores the art panel's picks on its Import row and does what the panel asked for.
    fn finish_art_panel(&mut self, action: Option<PanelAction>) {
        let Some(panel) = &self.art_panel else {
            return;
        };
        if let Target::Import(key) = &panel.target
            && let Some(choice) = panel.choice()
            && let Some(row) = self.rows.iter_mut().find(|r| r.key() == key)
            && row.art.as_ref() != Some(&choice)
        {
            row.art = Some(choice);
        }
        match action {
            Some(PanelAction::Close) => self.art_panel = None,
            Some(PanelAction::Apply(picks)) => {
                let (Target::Shortcut { key, app_id }, Some(source), Ok(steam)) =
                    (panel.target.clone(), self.source.clone(), &self.steam)
                else {
                    return;
                };
                let grid = steam.grid();
                self.replacing += 1;
                self.worker.spawn(move |_| {
                    let result =
                        art::replace(&*source, app_id, &grid, &picks).map_err(|e| e.to_string());
                    Some(Msg::ArtReplaced {
                        key,
                        app_id,
                        result,
                    })
                });
            }
            None => {}
        }
    }

    /// Opens the art panel for the shortcut `target`.
    fn open_shortcut_art(&mut self, target: Target) {
        let (Target::Shortcut { key, app_id }, Ok(steam)) = (&target, &self.steam) else {
            return;
        };
        let Some((name, _)) = self.manager.row_info(key, *app_id) else {
            return;
        };
        let current = slot_files(&steam.grid(), *app_id);
        self.art_panel = Some(ArtPanel::open(
            target,
            &name,
            None,
            current,
            self.source.as_ref(),
            &self.worker,
        ));
    }

    /// Shows Art and Saves for a shortcut. Closes them when the shortcut is gone.
    fn shortcut_side_panel(&mut self, ui: &mut egui::Ui) {
        let target = match self.side_tab {
            SideTab::Saves => self.saves_panel.as_ref().map(|p| (p.key.clone(), p.app_id)),
            SideTab::Art => match self.art_panel.as_ref().map(|p| &p.target) {
                Some(Target::Shortcut { key, app_id }) => Some((key.clone(), *app_id)),
                _ => None,
            },
        };
        let Some((key, app_id)) = target else {
            return;
        };
        let Some(info) = self.manager.shortcut_info(&key, app_id) else {
            self.art_panel = None;
            self.saves_panel = None;
            return;
        };
        let steam_root = self
            .steam
            .as_ref()
            .map(|s| s.root.path.clone())
            .unwrap_or_default();
        let mut tab = self.side_tab;
        let (mut art_action, mut saves_action) = (None, None);
        let max = (ui.available_width() - LIST_MIN_WIDTH).max(PANEL_MIN_WIDTH);
        let mut content = |ui: &mut egui::Ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut tab, SideTab::Art, RichText::new("Art").strong());
                ui.selectable_value(&mut tab, SideTab::Saves, RichText::new("Saves").strong());
            });
            ui.separator();
            match tab {
                SideTab::Art => {
                    if let Some(panel) = &mut self.art_panel {
                        art_action = panel.ui(
                            ui,
                            &info.name,
                            &info.exe,
                            &mut self.thumbs,
                            self.source.as_ref(),
                            &self.worker,
                        );
                    }
                }
                SideTab::Saves => {
                    if let Some(panel) = &mut self.saves_panel {
                        saves_action = panel.ui(
                            ui,
                            &info,
                            &self.sync_view,
                            self.manifest.as_deref(),
                            self.sync_setup.as_deref(),
                            &steam_root,
                        );
                    }
                }
            }
        };
        if self.settings.touch_layout {
            egui::CentralPanel::default().show(ui, content);
        } else {
            egui::Panel::right("art-panel")
                .default_size(420.0)
                .size_range(PANEL_MIN_WIDTH..=max)
                .resizable(true)
                .show(ui, &mut content);
        }
        if tab != self.side_tab {
            self.side_tab = tab;
            match tab {
                SideTab::Art if self.art_panel.is_none() => {
                    self.open_shortcut_art(Target::Shortcut { key, app_id });
                }
                SideTab::Saves if self.saves_panel.is_none() => {
                    self.saves_panel = Some(SavesPanel::new(key, app_id));
                }
                _ => {}
            }
        }
        if let Some(action) = saves_action {
            self.handle_saves(action);
        }
        self.finish_art_panel(art_action);
    }

    /// Opens the art panel for the Import row `i`, or closes it if it shows that row.
    fn toggle_import_art(&mut self, i: usize) {
        let row = &self.rows[i];
        let target = Target::Import(row.key().to_path_buf());
        if self.art_panel.as_ref().is_some_and(|p| p.target == target) {
            self.art_panel = None;
            return;
        }
        self.art_panel = Some(ArtPanel::open(
            target,
            &row.name,
            row.art.clone(),
            [None, None, None, None, None],
            self.source.as_ref(),
            &self.worker,
        ));
    }

    fn pick_folders(&self) {
        self.worker.spawn(|_| {
            rfd::FileDialog::new()
                .pick_folders()
                .map(Msg::PickedFolders)
        });
    }

    fn pick_files(&self) {
        self.worker
            .spawn(|_| rfd::FileDialog::new().pick_files().map(Msg::PickedFiles));
    }
}

impl eframe::App for SteamShelveApp {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        crate::layout::steam_insets(input);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        crate::layout::configure(ui.ctx(), self.settings.touch_layout);
        ui.set_style(ui.ctx().global_style());
        crate::layout::reserve_insets(ui);
        while let Ok(msg) = self.rx.try_recv() {
            self.handle(msg);
        }
        if let Some(setup) = &self.sync_setup
            && self.playing_checked.elapsed() >= PLAYING_POLL_INTERVAL
        {
            self.playing_checked = std::time::Instant::now();
            let syncer = setup.syncer();
            self.sync_view.playing = self
                .sync_view
                .local
                .keys()
                .filter(|id| syncer.is_playing(id))
                .cloned()
                .collect();
            self.sync_view.log.reload();
            ui.ctx().request_repaint_after(PLAYING_POLL_INTERVAL);
        }
        let attention =
            self.manager
                .sync_ids()
                .into_iter()
                .filter(|id| {
                    self.sync_view.local.contains_key(id)
                        && self.sync_view.checks.get(id).is_some_and(|c| {
                            crate::sync_ui::SaveState::from_check(c).needs_attention()
                        })
                })
                .collect();
        self.manager.set_attention(attention);
        let ctx = ui.ctx().clone();

        let touch_settings = self.settings.touch_layout && self.settings_draft.is_some();
        let touch = self.settings.touch_layout;
        let mut action = None;
        if touch_settings {
            self.settings_window(ui);
        } else if touch && self.game_page.is_some() {
            action = self.game_page_ui(ui);
        } else {
            egui::Panel::top("header").show(ui, |ui| self.header(ui));
            self.manager.art_selected = match self.art_panel.as_ref().map(|p| &p.target) {
                Some(Target::Shortcut { key, app_id }) => Some((key.clone(), *app_id)),
                _ => None,
            };
            match self.tab {
                Tab::Import => {
                    egui::Panel::bottom("footer").show(ui, |ui| self.footer(ui));
                    if !touch {
                        self.art_side_panel(ui);
                    }
                    egui::CentralPanel::default().show(ui, |ui| self.list(ui));
                }
                Tab::Shortcuts => {
                    egui::Panel::bottom("manager-footer").show(ui, |ui| self.shortcut_footer(ui));
                    if !touch {
                        self.shortcut_side_panel(ui);
                    }
                    let editable = self.shortcuts_editable();
                    egui::CentralPanel::default().show(ui, |ui| {
                        action = self.manager.show(
                            ui,
                            editable,
                            self.source.as_ref(),
                            &mut self.thumbs,
                            &self.worker,
                            &self.sync_view,
                        );
                    });
                }
            }
        }
        let block = self.write_block();
        let can_close = self.can_close_steam();
        if let Some(a) = self.manager.windows(&ctx, block, can_close).or(action) {
            self.handle_manager(a);
        }

        if !touch_settings {
            self.settings_window(ui);
        }
        if let Some(discovery) = &mut self.discovery
            && discovery.ui(&ctx, &self.worker)
        {
            self.discovery = None;
        }
        self.sync_view.log.window(&ctx, &self.sync_view.local);
        self.result_window(&ctx);
        self.quit_window(&ctx);
        if self.info.is_none() && self.error.is_none() && !self.confirm_quit {
            self.install_window(&ctx);
        }
        if let Some(info) = self.info.clone() {
            egui::Modal::new(egui::Id::unique("info")).show(&ctx, |ui| {
                ui.label(info);
                if ui.button("OK").clicked() {
                    self.info = None;
                }
            });
        }
        if let Some(error) = self.error.clone() {
            egui::Modal::new(egui::Id::unique("error")).show(&ctx, |ui| {
                ui.label(error);
                if ui.button("OK").clicked() {
                    self.error = None;
                }
            });
        }
    }
}

impl SteamShelveApp {
    fn shortcuts_editable(&self) -> bool {
        !self.busy() && !matches!(self.after_close, Some(AfterClose::Save { .. }))
    }

    /// Shows the Shortcuts footer, or the wait for Steam to close before saving.
    fn shortcut_footer(&mut self, ui: &mut egui::Ui) {
        let block = self.write_block();
        let can_close = self.can_close_steam();
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            if let Some(AfterClose::Save { .. }) = self.after_close {
                ui.spinner();
                ui.label("Saving when Steam has closed");
                if ui.button("Cancel").clicked() {
                    self.after_close = None;
                }
            } else {
                self.manager.footer(ui, block, can_close);
            }
        });
        ui.add_space(6.0);
    }

    fn install_window(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.install_dialog else {
            return;
        };
        match dialog.ui(ctx) {
            Some(crate::install_ui::Action::Install) => {
                let installation = dialog.installation.clone();
                self.worker.spawn(move |_| {
                    Some(Msg::AppImageInstalled(
                        installation.install().map_err(|e| e.to_string()),
                    ))
                });
            }
            Some(crate::install_ui::Action::Skip) => {
                self.install_dialog = None;
                self.settings.appimage_install_dismissed = true;
                self.save_settings();
            }
            None => {}
        }
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        if self.settings.touch_layout {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                self.tab_buttons(ui);
                ui.separator();
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(!self.busy(), egui::Button::new("Settings"))
                        .clicked()
                    {
                        self.open_settings();
                    }
                    let wrap =
                        egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true);
                    let size = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
                    ui.allocate_ui_with_layout(size, wrap, |ui| self.header_status(ui));
                });
            });
            ui.add_space(4.0);
            return;
        }
        ui.add_space(4.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            if ui
                .add_enabled(!self.busy(), egui::Button::new("Settings"))
                .clicked()
            {
                self.open_settings();
            }
            // A child as tall as the panel centres this row in the whole window. Give it
            // one row of height; wrapped rows extend it.
            let wrap = egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true);
            let size = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
            ui.allocate_ui_with_layout(size, wrap, |ui| self.header_status(ui));
        });

        ui.horizontal(|ui| self.tab_buttons(ui));
        ui.separator();
        if self.tab != Tab::Import {
            return;
        }

        ui.horizontal_wrapped(|ui| {
            let enabled = !self.busy();
            if ui
                .add_enabled(enabled, egui::Button::new("Add folders…"))
                .clicked()
            {
                self.pick_folders();
            }
            if ui
                .add_enabled(enabled, egui::Button::new("Add executables…"))
                .clicked()
            {
                self.pick_files();
            }
            if ui
                .add_enabled(
                    enabled && self.scanning == 0,
                    egui::Button::new("Find games…"),
                )
                .clicked()
            {
                self.discovery = Some(crate::discovery_ui::Discovery::open(&self.worker));
            }
            if ui
                .add_enabled(enabled && self.scanning == 0, egui::Button::new("Refresh"))
                .on_hover_text("Scan the folders again and reload Steam's shortcuts")
                .clicked()
            {
                self.reload_and_report();
                for folder in self.settings.scan_folders.clone() {
                    self.start_scan(folder);
                }
            }
            if self.scanning > 0 {
                ui.spinner();
                ui.label("Scanning…");
            }
        });

        if !self.settings.scan_folders.is_empty() {
            let mut remove = None;
            ui.horizontal_wrapped(|ui| {
                ui.label("Folders:");
                for (i, folder) in self.settings.scan_folders.iter().enumerate() {
                    ui.group(|ui| {
                        ui.label(folder.display().to_string());
                        if ui
                            .add_enabled(!self.busy(), egui::Button::new("×").small())
                            .on_hover_text("Stop scanning this folder")
                            .clicked()
                        {
                            remove = Some(i);
                        }
                    });
                }
            });
            if let Some(i) = remove {
                let folder = self.settings.scan_folders.remove(i);
                self.rows.retain(|r| r.folder.as_ref() != Some(&folder));
                self.save_settings();
                self.refresh_statuses();
            }
        }
        ui.add_space(4.0);
    }

    fn tab_buttons(&mut self, ui: &mut egui::Ui) {
        ui.selectable_value(&mut self.tab, Tab::Import, RichText::new("Import").strong());
        let broken = self.manager.broken();
        let pending = self.manager.pending();
        let mut label = "Shortcuts".to_owned();
        if broken > 0 {
            label.push_str(&format!("  ({broken} broken)"));
        }
        if pending > 0 {
            label.push_str(&format!("  ⏺ {pending}"));
        }
        ui.selectable_value(&mut self.tab, Tab::Shortcuts, RichText::new(label).strong());
    }

    /// Shows the app name, the Steam user and the Steam state.
    fn header_status(&mut self, ui: &mut egui::Ui) {
        let touch = self.settings.touch_layout;
        if !touch {
            ui.heading("SteamShelve");
            ui.separator();
        }
        let mut change_user = None;
        match &self.steam {
            Ok(steam) => {
                if steam.users.len() > 1 {
                    let label = |u: &SteamUser| match &u.persona_name {
                        Some(name) => format!("{name} ({})", u.account_id),
                        None => u.account_id.to_string(),
                    };
                    let mut selected = steam.user;
                    let pending = self.manager.pending() > 0;
                    ui.add_enabled_ui(!pending && !self.busy(), |ui| {
                        egui::ComboBox::from_id_salt("user")
                            .selected_text(label(&steam.users[steam.user]))
                            .show_ui(ui, |ui| {
                                for (i, user) in steam.users.iter().enumerate() {
                                    ui.selectable_value(&mut selected, i, label(user));
                                }
                            });
                    });
                    if selected != steam.user {
                        change_user = Some(selected);
                    }
                } else if let Some(name) = &steam.users[0].persona_name
                    && !touch
                {
                    ui.label(format!("User: {name}"));
                }
                if steam.root.flatpak {
                    ui.label(RichText::new("Flatpak Steam").color(ORANGE))
                        .on_hover_text(
                            "Flatpak Steam can only launch games in folders it has access to.",
                        );
                }
            }
            Err(err) => {
                ui.label(RichText::new(err).color(RED));
            }
        }
        if let Some(index) = change_user {
            self.select_user(index);
        }
        ui.separator();
        match self.steam_running {
            None => {
                ui.spinner();
            }
            Some(false) => {
                ui.label(RichText::new("Steam is closed").color(GREEN));
                if let Ok(steam) = &self.steam
                    && ui
                        .add_enabled(!self.busy(), egui::Button::new("Start Steam"))
                        .clicked()
                    && let Err(err) = steam::start(&steam.root)
                {
                    self.error = Some(format!("Cannot start Steam: {err}"));
                }
            }
            Some(true) => {
                ui.label(
                    RichText::new(if self.settings.touch_layout {
                        "Steam is running"
                    } else {
                        "Steam is running: close it to import"
                    })
                    .color(ORANGE),
                );
                if let Ok(steam) = &self.steam
                    && ui.button("Close Steam").clicked()
                    && let Err(err) = steam::request_shutdown(&steam.root)
                {
                    self.error = Some(format!("Cannot close Steam: {err}"));
                }
            }
        }
        ui.separator();
        match (&self.sync_setup, &self.sync_error) {
            (_, Some(err)) => {
                ui.label(RichText::new("☁ Save sync error").color(ORANGE))
                    .on_hover_text(err);
            }
            (Some(setup), None) => {
                if !self.sync_view.busy.is_empty() {
                    ui.spinner();
                }
                let mut hover = format!(
                    "{} · this device: {}\nClick for the sync log.",
                    setup.store.describe(),
                    setup.device
                );
                let mut text = RichText::new("☁ Save sync").color(GREEN);
                if let Some(notice) = setup.store.notice() {
                    hover.push_str(&format!("\n\nrclone: {notice}\nSee Settings → Save sync."));
                    text = RichText::new("☁ Save sync ⚠").color(ORANGE);
                }
                let clicked = ui
                    .add(
                        egui::Label::new(text)
                            .selectable(false)
                            .sense(egui::Sense::click()),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(hover)
                    .clicked();
                let unseen = self.sync_view.log.unseen();
                let badge = match unseen.as_slice() {
                    [] => None,
                    [one] => Some(one.message.clone()),
                    many => Some(format!("{} sync problems", many.len())),
                };
                let badge_clicked = badge.is_some_and(|text| {
                    ui.add(egui::Button::new(
                        RichText::new(format!("⚠ {text}")).color(ORANGE),
                    ))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text("Open the sync log")
                    .clicked()
                });
                if clicked || badge_clicked {
                    self.sync_view.log.show();
                }
            }
            (None, None) => {
                ui.label(RichText::new("☁ Save sync off").color(Color32::GRAY))
                    .on_hover_text("Set it up in Settings → Save sync");
            }
        }
    }

    fn open_settings(&mut self) {
        self.settings_draft = Some(SettingsDraft {
            touch_layout: self.settings.touch_layout,
            section: SettingsSection::General,
            api_key: self.settings.api_key.clone().unwrap_or_default(),
            steam_dir: self
                .settings
                .steam_dir
                .as_ref()
                .map(|d| d.display().to_string())
                .unwrap_or_default(),
            sync: SyncDraft::new(&self.settings.sync),
            transfer: Default::default(),
            detected_steam: SteamRoot::locate(None).ok().map(|r| r.path),
            error: None,
        });
    }

    /// Returns the visible rows, filtered, sorted and grouped. Steam tools are never
    /// visible.
    fn groups(&self) -> Vec<Group> {
        let needle = self.search.trim().to_lowercase();
        let mut visible: Vec<usize> = (0..self.rows.len())
            .filter(|&i| {
                let row = &self.rows[i];
                !is_tool_row(row)
                    && if row.excluded {
                        self.show_excluded
                    } else {
                        self.shown[Category::of(&row.status).index()]
                    }
                    && (needle.is_empty() || row.sort_name().to_lowercase().contains(&needle))
            })
            .collect();
        let name = |i: usize| self.rows[i].sort_name().to_lowercase();
        let category = |i: usize| Category::of(&self.rows[i].status);
        visible.sort_by(|&a, &b| {
            let order = match self.sort_key {
                SortKey::Name => name(a).cmp(&name(b)),
                SortKey::Status => category(a).cmp(&category(b)).then(name(a).cmp(&name(b))),
            };
            if self.sort_ascending {
                order
            } else {
                order.reverse()
            }
        });

        let groups = match self.group_by {
            GroupBy::None => vec![Group {
                key: String::new(),
                label: String::new(),
                rows: visible,
            }],
            GroupBy::Status => {
                let mut categories = Category::ALL.to_vec();
                if self.sort_key == SortKey::Status && !self.sort_ascending {
                    categories.reverse();
                }
                categories
                    .into_iter()
                    .map(|c| Group {
                        key: format!("status:{}", c.label()),
                        label: c.label().to_owned(),
                        rows: visible
                            .iter()
                            .copied()
                            .filter(|&i| category(i) == c)
                            .collect(),
                    })
                    .collect()
            }
            GroupBy::Folder => {
                let folders = self
                    .settings
                    .scan_folders
                    .iter()
                    .map(Some)
                    .chain(std::iter::once(None));
                folders
                    .map(|folder| Group {
                        key: format!("folder:{folder:?}"),
                        label: folder
                            .map_or("Picked executables".to_owned(), |f| f.display().to_string()),
                        rows: visible
                            .iter()
                            .copied()
                            .filter(|&i| self.rows[i].folder.as_ref() == folder)
                            .collect(),
                    })
                    .collect()
            }
        };
        groups.into_iter().filter(|g| !g.rows.is_empty()).collect()
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let mut counts = [0usize; 4];
        for row in self.rows.iter().filter(|r| !is_tool_row(r) && !r.excluded) {
            counts[Category::of(&row.status).index()] += 1;
        }
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Search names…")
                    .desired_width(200.0),
            );
            ui.separator();
            for category in Category::ALL {
                let text = format!("{} {}", category.label(), counts[category.index()]);
                ui.toggle_value(&mut self.shown[category.index()], text)
                    .on_hover_text(category.hint());
            }
            ui.separator();
            let excluded = self
                .rows
                .iter()
                .filter(|r| !is_tool_row(r) && r.excluded)
                .count();
            ui.checkbox(&mut self.show_excluded, format!("Show excluded {excluded}"));
            ui.separator();
            let group_label = ui.label("Group by");
            egui::ComboBox::from_id_salt("group_by")
                .selected_text(self.group_by.label())
                .show_ui(ui, |ui| {
                    for group_by in [GroupBy::Status, GroupBy::Folder, GroupBy::None] {
                        ui.selectable_value(&mut self.group_by, group_by, group_by.label());
                    }
                })
                .response
                .labelled_by(group_label.id);
            ui.separator();
            if !self.settings.touch_layout {
                cards::view_switch(ui, &mut self.grid_view);
            }
            ui.separator();
            if let Some((done, total)) = self.checking {
                ui.spinner();
                ui.label(format!("Checking names {done}/{total}"));
            } else {
                let response = ui
                    .add_enabled(
                        self.has_api_key && !self.busy(),
                        egui::Button::new("Check names"),
                    )
                    .on_hover_text("Show SteamGridDB's title where it differs from the name")
                    .on_disabled_hover_text("Set a SteamGridDB API key in Settings");
                if response.clicked() {
                    self.check_names();
                }
            }
            let suggestions = self.suggestion_count();
            if suggestions > 0
                && ui
                    .add_enabled(
                        !self.busy(),
                        egui::Button::new(format!("Use all suggestions ({suggestions})")),
                    )
                    .clicked()
            {
                self.use_all_suggestions();
            }
        });
        ui.add_space(4.0);
    }

    /// Returns how many rows have a SteamGridDB title suggestion for their current name.
    fn suggestion_count(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| {
                matches!(&r.title, Some((checked, TitleCheck::Suggest(_))) if *checked == r.name)
            })
            .count()
    }

    /// Renames every row with a suggestion to the suggested title.
    fn use_all_suggestions(&mut self) {
        for row in &mut self.rows {
            if let Some((checked, TitleCheck::Suggest(title))) = &row.title
                && *checked == row.name
            {
                let title = title.clone();
                row.title = Some((title.clone(), TitleCheck::Same));
                row.sorted_name.clone_from(&title);
                row.name = title;
            }
        }
        self.refresh_statuses();
    }

    fn list(&mut self, ui: &mut egui::Ui) {
        if self.settings.touch_layout {
            self.touch_list(ui);
            return;
        }
        if self.rows.is_empty() {
            empty_import(ui);
            return;
        }
        self.toolbar(ui);
        if self.grid_view {
            self.import_cards(ui);
            return;
        }
        let groups = self.groups();
        let visible: Vec<usize> = groups.iter().flat_map(|g| g.rows.iter().copied()).collect();
        let grouped = self.group_by != GroupBy::None;
        let busy = self.busy();
        let mut changed = false;
        let mut remove = None;
        let mut exclude = None;
        let mut toggle_group = None;
        let mut open_art = None;
        let art_target = self.art_panel.as_ref().map(|p| p.target.clone());
        let mut lines = Vec::new();
        for (g, group) in groups.iter().enumerate() {
            if grouped {
                lines.push(Line::Group(g));
                if self.collapsed.contains(&group.key) {
                    continue;
                }
            }
            lines.extend(group.rows.iter().map(|&i| Line::Row(i)));
        }
        egui::ScrollArea::horizontal()
            .auto_shrink(false)
            .show(ui, |ui| {
                let view = ui.clip_rect();
                let width = ui.available_width();
                let row_height = ui.spacing().interact_size.y + 4.0;
                let mut columns = table::Columns::new(ui, "import");
                egui_extras::TableBuilder::new(ui)
                    .id_salt("import")
                    .striped(true)
                    .resizable(false)
                    .auto_shrink(false)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(columns.fixed(20.0))
                    .column(columns.column((width * 0.175).clamp(145.0, 285.0), 80.0))
                    .column(columns.column((width * 0.3).clamp(160.0, 360.0), 80.0))
                    .column(columns.column((width * 0.2).clamp(110.0, 260.0), 60.0))
                    .column(columns.column(44.0, 36.0))
                    .column(egui_extras::Column::remainder().at_least(105.0))
                    .header(row_height, |mut header| {
                        columns.header_cell(&mut header, |ui| {
                            if select_all_checkbox(ui, &mut self.rows, &visible, busy) {
                                changed = true;
                            }
                        });
                        columns.header_cell(&mut header, |ui| {
                            table::sort_header(
                                ui,
                                "Name",
                                SortKey::Name,
                                &mut self.sort_key,
                                &mut self.sort_ascending,
                            );
                        });
                        columns.header_cell(&mut header, |ui| {
                            ui.strong("Executable");
                        });
                        columns.header_cell(&mut header, |ui| {
                            table::sort_header(
                                ui,
                                "Status",
                                SortKey::Status,
                                &mut self.sort_key,
                                &mut self.sort_ascending,
                            );
                        });
                        columns.header_cell(&mut header, |ui| {
                            ui.strong("Art");
                        });
                        header.col(|_| {});
                    })
                    .body(|body| {
                        body.rows(row_height, lines.len(), |mut table_row| {
                            match lines[table_row.index()] {
                                Line::Group(g) => {
                                    let group = &groups[g];
                                    let collapsed = self.collapsed.contains(&group.key);
                                    table_row.col(|ui| {
                                        if select_all_checkbox(
                                            ui,
                                            &mut self.rows,
                                            &group.rows,
                                            busy,
                                        ) {
                                            changed = true;
                                        }
                                    });
                                    let count = |f: fn(&Row) -> bool| {
                                        group.rows.iter().filter(|&&i| f(&self.rows[i])).count()
                                    };
                                    let detail = format!(
                                        "{} · {} new · {} selected",
                                        group.rows.len(),
                                        count(|r| !r.excluded && r.status.is_new()),
                                        count(Row::will_import)
                                    );
                                    table_row.col(|ui| {
                                        let header = table::group_header(
                                            ui,
                                            view,
                                            collapsed,
                                            &group.label,
                                            &detail,
                                        );
                                        if header.clicked() {
                                            toggle_group = Some(group.key.clone());
                                        }
                                    });
                                    for _ in 2..6 {
                                        table_row.col(|_| {});
                                    }
                                }
                                Line::Row(i) => {
                                    let row = &mut self.rows[i];
                                    table_row.col(|ui| {
                                        ui.add_enabled_ui(!busy && row.can_check(), |ui| {
                                            if ui
                                                .checkbox(&mut row.checked, "")
                                                .accessible_name(format!("Select {}", row.name))
                                                .changed()
                                            {
                                                row.touched = true;
                                                changed = true;
                                            }
                                        });
                                    });
                                    table_row.col(|ui| {
                                        let checked = row
                                            .title
                                            .as_ref()
                                            .is_some_and(|(name, _)| *name == row.name);
                                        let reserve = if checked { 28.0 } else { 0.0 };
                                        let size = [
                                            (ui.available_width() - reserve).max(40.0),
                                            ui.spacing().interact_size.y,
                                        ];
                                        ui.add_enabled_ui(!busy, |ui| {
                                            let field = egui::TextEdit::singleline(&mut row.name)
                                                .id(egui::Id::unique(("import-name", &row.exe)));
                                            if ui
                                                .add_sized(size, field)
                                                .accessible_name("Name")
                                                .lost_focus()
                                            {
                                                row.sorted_name.clone_from(&row.name);
                                                changed = true;
                                            }
                                        });
                                        if let Some((checked, check)) = &row.title
                                            && *checked == row.name
                                            && let Some(title) = title_check_ui(ui, check, !busy)
                                        {
                                            row.title = Some((title.clone(), TitleCheck::Same));
                                            row.sorted_name.clone_from(&title);
                                            row.name = title;
                                            changed = true;
                                        }
                                    });
                                    table_row.col(|ui| {
                                        let width = ui.available_width();
                                        exe_cell(ui, row, busy, width, &mut changed);
                                    });
                                    table_row.col(|ui| {
                                        if row.excluded {
                                            ui.label("Excluded");
                                        } else {
                                            status_cell(ui, row);
                                        }
                                    });
                                    let selected = matches!(
                                        &art_target,
                                        Some(Target::Import(key)) if key == row.key()
                                    );
                                    table_row.col(|ui| {
                                        if art_cell(ui, row, selected, self.has_api_key && !busy) {
                                            open_art = Some(i);
                                        }
                                    });
                                    table_row.col(|ui| {
                                        if exclusion_button(ui, row, busy).clicked() {
                                            exclude = Some(i);
                                        }
                                        if row.folder.is_none()
                                            && ui
                                                .add_enabled(!busy, egui::Button::new("×").small())
                                                .on_hover_text("Remove from the list")
                                                .clicked()
                                        {
                                            remove = Some(i);
                                        }
                                    });
                                }
                            }
                        });
                    });
                if visible.is_empty() {
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("No games match the search and filters.")
                            .color(Color32::GRAY),
                    );
                }
            });
        if let Some(key) = toggle_group
            && !self.collapsed.remove(&key)
        {
            self.collapsed.insert(key);
        }
        if let Some(i) = open_art {
            self.toggle_import_art(i);
        }
        if let Some(i) = exclude {
            self.toggle_excluded(i);
        }
        if let Some(i) = remove {
            self.rows.remove(i);
            changed = true;
        }
        if changed {
            self.refresh_statuses();
        }
    }

    /// Shows the visible rows as cards with their portraits. Looks up the portraits of
    /// new games on screen that have none yet.
    fn import_cards(&mut self, ui: &mut egui::Ui) {
        let groups = self.groups();
        let grouped = self.group_by != GroupBy::None;
        let busy = self.busy();
        let art_target = self.art_panel.as_ref().map(|p| p.target.clone());
        let no_portraits = HashMap::new();
        let portraits = self.steam.as_ref().map_or(&no_portraits, |s| &s.portraits);
        let mut changed = false;
        let mut exclude = None;
        let mut toggle_group = None;
        let mut open_art = None;
        let mut open_page = None;
        let touch = self.settings.touch_layout;
        let mut lookups: Vec<String> = Vec::new();
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                for group in &groups {
                    if grouped {
                        let collapsed = self.collapsed.contains(&group.key);
                        ui.horizontal(|ui| {
                            if select_all_checkbox(ui, &mut self.rows, &group.rows, busy) {
                                changed = true;
                            }
                            let arrow = if collapsed { "⏵" } else { "⏷" };
                            let title = RichText::new(format!("{arrow} {}", group.label)).strong();
                            if ui.add(egui::Button::new(title).frame(false)).clicked() {
                                toggle_group = Some(group.key.clone());
                            }
                            ui.label(
                                RichText::new(group.rows.len().to_string()).color(Color32::GRAY),
                            );
                        });
                        if collapsed {
                            continue;
                        }
                    }
                    cards::rows(ui, &group.rows, |ui, i| {
                        ui.vertical(|ui| {
                            let row = &self.rows[i];
                            let name = row.name.trim();
                            let picture = match &row.status {
                                Status::AlreadyImported { name } => portraits
                                    .get(name)
                                    .map_or(Picture::None, |p| Picture::File(p)),
                                _ if !row.can_check() || self.source.is_none() => Picture::None,
                                _ => match (&row.art, self.previews.get(name)) {
                                    (Some(choice), _) => {
                                        choice.image(ArtKind::Portrait).map_or(Picture::None, |i| {
                                            Picture::Url(i.thumb.as_deref().unwrap_or(&i.url))
                                        })
                                    }
                                    (None, Some(Some(Ok(Some((_, Some(i))))))) => {
                                        Picture::Url(i.thumb.as_deref().unwrap_or(&i.url))
                                    }
                                    (None, Some(Some(_))) => Picture::None,
                                    (None, Some(None)) => Picture::Loading,
                                    (None, None) => {
                                        let next = egui::Rect::from_min_size(
                                            ui.cursor().min,
                                            cards::portrait_size(ui),
                                        );
                                        if ui.is_rect_visible(next) && !name.is_empty() {
                                            lookups.push(name.to_owned());
                                        }
                                        Picture::Loading
                                    }
                                },
                            };
                            let mut checked = row.checked;
                            let card = Card {
                                picture,
                                name: &row.name,
                                status: if row.excluded {
                                    ("Excluded".into(), Color32::GRAY)
                                } else {
                                    status_text(&row.status)
                                },
                                selected: matches!(
                                    &art_target,
                                    Some(Target::Import(key)) if key == row.key()
                                ),
                                dimmed: row.excluded
                                    || Category::of(&row.status) == Category::Unusable,
                            };
                            let output = cards::card(
                                ui,
                                &card,
                                Some((&mut checked, !busy && row.can_check())),
                                &mut self.thumbs,
                                self.source.as_ref(),
                                &self.worker,
                            );
                            if output.clicked && touch {
                                open_page = Some(row.key().to_path_buf());
                            } else if output.clicked && row.can_check() && self.has_api_key && !busy
                            {
                                open_art = Some(i);
                            }
                            if !touch && exclusion_button(ui, row, busy).clicked() {
                                exclude = Some(i);
                            }
                            if output.toggled {
                                let row = &mut self.rows[i];
                                row.checked = checked;
                                row.touched = true;
                                changed = true;
                            }
                        });
                    });
                }
                if groups.is_empty() {
                    ui.label(
                        RichText::new("No games match the search and filters.")
                            .color(Color32::GRAY),
                    );
                }
            });
        lookups.dedup();
        for name in lookups {
            self.start_preview(name);
        }
        if let Some(key) = toggle_group
            && !self.collapsed.remove(&key)
        {
            self.collapsed.insert(key);
        }
        if let Some(i) = open_art {
            self.toggle_import_art(i);
        }
        if let Some(key) = open_page {
            self.open_page(Target::Import(key), touch::PageTab::Details);
        }
        if let Some(i) = exclude {
            self.toggle_excluded(i);
        }
        if changed {
            self.refresh_statuses();
        }
    }

    /// Looks up the portrait preview of `name` unless it is known, running, or too many
    /// lookups run.
    fn start_preview(&mut self, name: String) {
        let Some(source) = self.source.clone() else {
            return;
        };
        if self.previews_running >= MAX_PREVIEWS || self.previews.contains_key(&name) {
            return;
        }
        self.previews_running += 1;
        self.previews.insert(name.clone(), None);
        self.worker.spawn(move |_| {
            let result = art::portrait_preview(&*source, &name).map_err(|e| e.to_string());
            Some(Msg::Preview { name, result })
        });
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        if self.settings.touch_layout {
            self.touch_footer(ui);
            return;
        }
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            let selected = self.rows.iter().filter(|r| r.will_import()).count();
            let importable = self
                .rows
                .iter()
                .filter(|r| !r.excluded && r.status.is_new())
                .count();
            let pending_edits = self.manager.pending() > 0;
            let ready = selected > 0 && !pending_edits;
            let close_first = ready && self.can_close_steam();
            let can_import = ready && (close_first || self.write_block().is_none());
            let label = if close_first {
                format!("Close Steam and import {selected}")
            } else {
                format!("Import {selected}")
            };
            let response =
                ui.add_enabled(can_import, egui::Button::new(RichText::new(label).strong()));
            let response = if pending_edits {
                response.on_disabled_hover_text(
                    "Save or discard the changes in the Shortcuts tab first",
                )
            } else {
                match self.write_block() {
                    Some(reason) if selected > 0 => response.on_disabled_hover_text(reason),
                    _ => response,
                }
            };
            if response.clicked() {
                if close_first {
                    self.close_steam_then(AfterClose::Import);
                } else {
                    self.start_import();
                }
            }
            if let Some(AfterClose::Import) = self.after_close {
                ui.spinner();
                ui.label("Importing when Steam has closed");
                if ui.button("Cancel").clicked() {
                    self.after_close = None;
                }
            }
            let total = self.rows.iter().filter(|r| !is_tool_row(r)).count();
            let shown: usize = self.groups().iter().map(|g| g.rows.len()).sum();
            if self.settings.touch_layout {
                ui.label(format!("{selected} selected · {importable} new"));
            } else {
                ui.label(format!(
                    "{total} games · {importable} new · {selected} selected · {shown} shown"
                ));
            }
            if let ImportState::Running(text) = &self.import {
                ui.spinner();
                ui.label(text);
            } else if !self.has_api_key {
                ui.label(
                    RichText::new(if self.settings.touch_layout {
                        "Art off"
                    } else {
                        "No SteamGridDB API key: art will be skipped"
                    })
                    .color(ORANGE),
                );
            }
        });
        ui.add_space(6.0);
    }

    fn settings_window(&mut self, parent: &mut egui::Ui) {
        let ctx = parent.ctx().clone();
        let touch = self.settings.touch_layout;
        if self.settings_draft.is_none() {
            return;
        }
        let shortcut_block = self.write_block().or_else(|| {
            (self.manager.pending() > 0).then_some("Save or discard shortcut changes first")
        });
        let already_added = self.steam.as_ref().is_ok_and(|steam| {
            steamshelve_core::program::has_shortcut(&steam.shortcuts, Path::new(&self.program))
        });
        let mut add_to_steam = false;
        let mut apply_steam_shortcut_art = false;
        let busy = self.busy();
        let Some(draft) = &mut self.settings_draft else {
            return;
        };
        let mut open = true;
        let mut save = false;
        let mut browse = false;
        let mut draft_action = None;
        let mut transfer_action = None;
        let transferring = draft.transfer.busy;
        let manifest_date =
            steamshelve_core::sync::data_dir().and_then(|d| saves::manifest_info(&d).downloaded);
        let updating = self.manifest_updating;
        let mut update_manifest = false;
        let mut install_appimage = false;
        let max_height = (ctx.content_rect().height() - 120.0).max(200.0);
        if touch {
            egui::Panel::top("settings-title").show(parent, |ui| {
                ui.heading("Settings");
                ui.horizontal_wrapped(|ui| {
                    for (section, label) in [
                        (SettingsSection::General, "General"),
                        (SettingsSection::Sync, "Save sync"),
                        (SettingsSection::Transfer, "Transfer setup"),
                    ] {
                        ui.selectable_value(&mut draft.section, section, label);
                    }
                });
            });
            egui::Panel::bottom("settings-buttons").show(parent, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!transferring, egui::Button::new("Cancel"))
                        .clicked()
                    {
                        open = false;
                    }
                    save = ui
                        .add_enabled(
                            !transferring && !draft.sync.working(),
                            egui::Button::new("Save"),
                        )
                        .clicked();
                });
            });
        }
        let mut general = |ui: &mut egui::Ui| {
            if !touch {
                ui.label(RichText::new("General").strong());
                ui.separator();
            }
            egui::Grid::new("settings")
                .num_columns(if touch { 1 } else { 2 })
                .min_row_height(if touch {
                    0.0
                } else {
                    ui.spacing().interact_size.y
                })
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    if !touch {
                        ui.label("Touch layout");
                    }
                    ui.checkbox(
                        &mut draft.touch_layout,
                        if touch { "Touch layout" } else { "Enabled" },
                    );
                    ui.end_row();

                    ui.label("SteamGridDB API key");
                    if touch {
                        ui.end_row();
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut draft.api_key)
                            .password(true)
                            .desired_width(if touch { ui.available_width() } else { 320.0 }),
                    )
                    .on_hover_text(format!(
                        "From steamgriddb.com → Preferences → API. {} overrides it.",
                        config::API_KEY_ENV
                    ));
                    ui.end_row();
                    if std::env::var(config::API_KEY_ENV).is_ok_and(|k| !k.trim().is_empty()) {
                        ui.label("");
                        used_note(ui, &format!("Using the key in {}", config::API_KEY_ENV));
                        ui.end_row();
                    }

                    ui.label("Steam folder");
                    if touch {
                        ui.end_row();
                    }
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            let hint = draft
                                .detected_steam
                                .as_deref()
                                .map(|d| d.display().to_string())
                                .unwrap_or_default();
                            ui.add(
                                egui::TextEdit::singleline(&mut draft.steam_dir)
                                    .hint_text(hint)
                                    .desired_width(if touch {
                                        (ui.available_width() - 125.0).max(120.0)
                                    } else {
                                        240.0
                                    }),
                            );
                            browse = ui.button("Browse…").clicked();
                        });
                        if draft.steam_dir.trim().is_empty() {
                            match &draft.detected_steam {
                                Some(_) => used_note(ui, "Detected"),
                                None => {
                                    ui.colored_label(
                                        ORANGE,
                                        "No Steam install found; set its folder",
                                    );
                                }
                            }
                        }
                    });
                    ui.end_row();

                    if let Some(installation) = &self.appimage {
                        ui.label("Application menu");
                        if touch {
                            ui.end_row();
                        }
                        if installation.installed() {
                            ui.label("Installed");
                        } else {
                            install_appimage = ui.button("Install…").clicked();
                        }
                        ui.end_row();
                    }

                    ui.label("Steam shortcut");
                    if touch {
                        ui.end_row();
                    }
                    if already_added {
                        apply_steam_shortcut_art = ui
                            .add_enabled(!busy, egui::Button::new("Apply SteamShelve art"))
                            .on_hover_text("Backs up and replaces the shortcut's library art")
                            .clicked();
                    } else {
                        add_to_steam = ui
                            .add_enabled(
                                shortcut_block.is_none(),
                                egui::Button::new("Add SteamShelve to Steam"),
                            )
                            .on_disabled_hover_text(shortcut_block.unwrap_or_default())
                            .clicked();
                    }
                    ui.end_row();

                    if touch
                        && !already_added
                        && let Some(reason) = shortcut_block
                    {
                        ui.colored_label(ORANGE, reason);
                        ui.end_row();
                    }
                    ui.label("Save list");
                    if touch {
                        ui.end_row();
                    }
                    ui.horizontal(|ui| {
                        ui.label(match manifest_date.as_deref() {
                            Some(date) => {
                                format!("Downloaded {}", short_time(date))
                            }
                            None => "Not downloaded".to_owned(),
                        });
                        if updating {
                            ui.spinner();
                        } else if ui.button("Update now").clicked() {
                            update_manifest = true;
                        }
                    });
                    ui.end_row();

                    ui.label("Version");
                    if touch {
                        ui.end_row();
                    }
                    ui.label(steamshelve_core::version());
                    ui.end_row();
                });
        };
        let mut content = |ui: &mut egui::Ui| {
            egui::ScrollArea::vertical()
                .max_height(if touch {
                    ui.available_height()
                } else {
                    max_height
                })
                .show(ui, |ui| {
                    if !touch {
                        ui.set_width(560.0);
                    }
                    if !touch || draft.section == SettingsSection::Transfer {
                        ui.add_enabled_ui(!draft.sync.working(), |ui| {
                            transfer_action = draft.transfer.ui(
                                ui,
                                (!draft.sync.rclone.trim().is_empty())
                                    .then(|| Path::new(draft.sync.rclone.trim())),
                            );
                        });
                    }
                    ui.add_enabled_ui(!transferring && transfer_action.is_none(), |ui| {
                        if !touch || draft.section == SettingsSection::General {
                            general(ui);
                        }
                        if !touch || draft.section == SettingsSection::Sync {
                            ui.add_space(8.0);
                            ui.label(RichText::new("Save sync").strong());
                            ui.separator();
                            draft_action = draft.sync.ui(ui);
                        }
                        if let Some(error) = &draft.error {
                            ui.colored_label(RED, error);
                        }
                        ui.add_space(6.0);
                        if !touch {
                            save = ui.button("Save").clicked();
                        }
                    });
                });
        };
        if touch {
            egui::CentralPanel::default().show(parent, content);
        } else {
            egui::Window::new("Settings")
                .open(&mut open)
                .collapsible(false)
                .auto_sized()
                .show(&ctx, &mut content);
        }
        if let Some(action) = transfer_action {
            let mut settings = self.settings.clone();
            let mut ready = Ok(());
            if matches!(action, crate::transfer_ui::Action::Import(_)) {
                settings.api_key =
                    (!draft.api_key.trim().is_empty()).then(|| draft.api_key.trim().to_owned());
                ready = draft.sync.transfer_settings().map(|s| settings.sync = s);
            }
            match ready {
                Ok(()) => self
                    .worker
                    .spawn(move |_| Some(Msg::Transfer(crate::transfer_ui::run(action, settings)))),
                Err(error) => {
                    draft
                        .transfer
                        .finished(crate::transfer_ui::Message::Imported(Err(error)));
                }
            }
        }
        if add_to_steam {
            self.add_to_steam();
        }
        if apply_steam_shortcut_art {
            self.apply_steam_shortcut_art();
        }
        if install_appimage {
            self.install_dialog = self.appimage.clone().map(crate::install_ui::Install::new);
        }
        if update_manifest {
            self.load_manifest(true);
        }
        if browse {
            self.worker.spawn(|_| {
                rfd::FileDialog::new()
                    .pick_folder()
                    .map(Msg::PickedSteamDir)
            });
        }
        match draft_action {
            Some(DraftAction::BrowseRclone) => self
                .worker
                .spawn(|_| rfd::FileDialog::new().pick_file().map(Msg::PickedRclone)),
            Some(DraftAction::BrowseFolder) => self.worker.spawn(|_| {
                rfd::FileDialog::new()
                    .pick_folder()
                    .map(Msg::PickedSyncFolder)
            }),
            Some(DraftAction::CreateRemote {
                rclone,
                name,
                kind,
                options,
            }) => {
                self.worker.spawn(move |_| {
                    let options: Vec<(&str, &str)> = options
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_str()))
                        .collect();
                    let result = cloud::create_remote(&rclone, &name, &kind, &options)
                        .map(|()| name)
                        .map_err(|e| e.to_string());
                    Some(Msg::RemoteCreated(result))
                });
            }
            Some(DraftAction::SetDriveClient {
                rclone,
                name,
                client_id,
                client_secret,
            }) => {
                self.worker.spawn(move |_| {
                    let result =
                        cloud::set_drive_client(&rclone, &name, &client_id, &client_secret)
                            .map(|()| name)
                            .map_err(|e| e.to_string());
                    Some(Msg::RemoteUpdated(result))
                });
            }
            Some(DraftAction::Reconnect { rclone, name }) => self.worker.spawn(move |_| {
                let result = cloud::reconnect_remote(&rclone, &name)
                    .map(|()| name)
                    .map_err(|e| e.to_string());
                Some(Msg::RemoteCreated(result))
            }),
            Some(DraftAction::InstallRclone) => self.worker.spawn(|_| {
                let result = setup::install_dir()
                    .ok_or_else(|| "no data folder found for this user".to_owned())
                    .and_then(|dir| setup::install_rclone(&dir).map_err(|e| e.to_string()))
                    .map(|(path, _)| path);
                Some(Msg::RcloneInstalled(result))
            }),
            Some(DraftAction::LookUp { setting, remote }) => self
                .worker
                .spawn(move |_| Some(Msg::SetupLookedUp(setup::look_up(&setting, &remote)))),
            Some(DraftAction::Test { settings, key }) => self.worker.spawn(move |_| {
                let result = cloud::open(&settings)
                    .map_err(|e| setup::problem(&e.to_string()))
                    .and_then(|store| setup::test_store(store.as_ref()));
                Some(Msg::SetupTested { key, result })
            }),
            None => {}
        }
        let Some(draft) = &mut self.settings_draft else {
            return;
        };
        if save {
            let sync = match draft.sync.settings() {
                Ok(sync) => sync,
                Err(err) => {
                    draft.error = Some(err);
                    return;
                }
            };
            let steam_dir = draft.steam_dir.trim();
            let steam_dir = (!steam_dir.is_empty()).then(|| PathBuf::from(steam_dir));
            if steam_dir != self.settings.steam_dir && self.manager.pending() > 0 {
                draft.error = Some(
                    "Save or discard the changes in the Shortcuts tab before changing the Steam \
                     folder."
                        .to_owned(),
                );
                return;
            }
            if let Some(dir) = &steam_dir
                && let Err(err) = SteamRoot::at(dir)
            {
                draft.error = Some(err.to_string());
                return;
            }
            let api_key = draft.api_key.trim();
            let api_key = (!api_key.is_empty()).then(|| api_key.to_owned());
            if api_key != self.settings.api_key {
                // Previews that failed with the old key are looked up again.
                self.previews.clear();
            }
            self.settings.touch_layout = draft.touch_layout;
            self.settings.api_key = api_key;
            self.settings.steam_dir = steam_dir;
            let sync_changed = self.settings.sync != sync;
            self.settings.sync = sync;
            self.save_settings();
            if sync_changed {
                self.open_sync();
            }
            self.source = art_source();
            self.has_api_key = self.source.is_some();
            self.settings_draft = None;
            self.reload_and_report();
        } else if !open && !draft.transfer.busy {
            self.settings_draft = None;
        }
    }

    /// Returns whether quitting would stop work that writes files.
    fn writing(&self) -> bool {
        self.busy()
            || self.install_dialog.as_ref().is_some_and(|d| d.working)
            || self
                .settings_draft
                .as_ref()
                .is_some_and(|d| d.transfer.busy)
            || self.replacing > 0
            || !self.sync_view.busy.is_empty()
            || self
                .saves_panel
                .as_ref()
                .is_some_and(|p| p.working.is_some())
    }

    /// Stops the window from closing while the Shortcuts tab has unsaved changes or a job
    /// writes files, and asks whether to quit anyway.
    fn quit_window(&mut self, ctx: &egui::Context) {
        let pending = self.manager.pending();
        let writing = self.writing();
        if ctx.input(|i| i.viewport().close_requested())
            && (pending > 0 || writing)
            && !self.quit_anyway
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_quit = true;
        }
        if !self.confirm_quit {
            return;
        }
        egui::Modal::new(egui::Id::unique("quit")).show(ctx, |ui| {
            if writing {
                ui.heading("Quit while working?");
                ui.label("Files are being written. Quitting stops the current work.");
            } else {
                ui.heading("Quit without saving?");
            }
            if pending > 0 {
                ui.label(format!("Unsaved changes in the Shortcuts tab: {pending}."));
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui
                    .button(if writing {
                        "Quit anyway"
                    } else {
                        "Quit without saving"
                    })
                    .clicked()
                {
                    self.quit_anyway = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if ui.button("Cancel").clicked() {
                    self.confirm_quit = false;
                }
            });
        });
    }

    fn result_window(&mut self, ctx: &egui::Context) {
        let ImportState::Done(result) = &self.import else {
            return;
        };
        let mut close = false;
        let mut start_steam = false;
        let steam_closed = self.steam_running == Some(false);
        egui::Modal::new(egui::Id::unique("result")).show(ctx, |ui| {
            ui.set_max_width(640.0);
            match result {
                Ok(report) => {
                    ui.heading(format!(
                        "Imported {}",
                        table::count(report.added.len(), "game")
                    ));
                    egui::ScrollArea::vertical()
                        .max_height(360.0)
                        .show(ui, |ui| {
                            for added in &report.added {
                                ui.label(RichText::new(&added.name).strong());
                                if let Some(art) = &added.art {
                                    ui.label(art_summary(art));
                                }
                                ui.add_space(4.0);
                            }
                            for (exe, status) in &report.skipped {
                                ui.label(format!(
                                    "Skipped {}: {}",
                                    exe.display(),
                                    status_text(status).0
                                ));
                            }
                        });
                    if let Some(backup) = &report.backup {
                        ui.small(format!("Backup: {}", backup.display()));
                    }
                    if !report.added.is_empty() {
                        ui.label("Start Steam to see the new shortcuts.");
                    }
                }
                Err(err) => {
                    ui.heading("Import failed");
                    ui.colored_label(RED, err);
                }
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                close = ui.button("OK").clicked();
                let added = matches!(result, Ok(report) if !report.added.is_empty());
                if added && steam_closed {
                    start_steam = ui.button("Start Steam").clicked();
                }
            });
        });
        if start_steam {
            close = true;
            if let Ok(steam) = &self.steam
                && let Err(err) = steam::start(&steam.root)
            {
                self.error = Some(format!("Cannot start Steam: {err}"));
            }
        }
        if close {
            self.import = ImportState::Idle;
        }
    }
}

/// Shows a select-all checkbox for the rows at `indices`: checked when every new row is
/// checked, mixed when some are. Checking it checks every new row; unchecking it
/// unchecks every row, including Steam games checked one by one. Returns true if rows
/// changed.
fn select_all_checkbox(ui: &mut egui::Ui, rows: &mut [Row], indices: &[usize], busy: bool) -> bool {
    let new = indices
        .iter()
        .filter(|&&i| !rows[i].excluded && rows[i].status.is_new())
        .count();
    let checked = indices.iter().filter(|&&i| rows[i].will_import()).count();
    let mut all = new > 0 && checked == new;
    let response = ui
        .add_enabled(
            !busy && new > 0,
            egui::Checkbox::without_text(&mut all).indeterminate(checked > 0 && checked < new),
        )
        .on_hover_text("Select or deselect all new games");
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::CheckBox,
            !busy && new > 0,
            all,
            "Select all",
        )
    });
    if !response.changed() {
        return false;
    }
    for &i in indices {
        let row = &mut rows[i];
        if !row.can_check() || (all && !row.status.is_new()) {
            continue;
        }
        row.checked = all;
        row.touched = true;
    }
    true
}

fn exclusion_button(ui: &mut egui::Ui, row: &Row, busy: bool) -> egui::Response {
    let label = if row.excluded { "Include" } else { "Exclude" };
    let button = egui::Button::new(label);
    let button = if crate::layout::touch(ui) {
        button
    } else {
        button.small()
    };
    let response = ui.add_enabled(!busy && !row.exes.is_empty(), button);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            response.enabled(),
            row.exclusion_label(),
        )
    });
    response.on_disabled_hover_text(if row.exes.is_empty() {
        "No executable was found for this game."
    } else {
        "An import is running."
    })
}

/// Shows the executable of `row`: a label, or a dropdown `width` wide when the game has
/// several.
fn exe_cell(ui: &mut egui::Ui, row: &mut Row, busy: bool, width: f32, changed: &mut bool) {
    if row.exes.len() <= 1 {
        let text = if row.exes.is_empty() {
            "—".to_owned()
        } else {
            row.exe_label(&row.exe)
        };
        ui.label(text).on_hover_text(row.exe.display().to_string());
        return;
    }
    let mut selected = row.exe.clone();
    ui.add_enabled_ui(!busy && !row.excluded, |ui| {
        egui::ComboBox::from_id_salt(("exe", &row.exe, &row.game_dir))
            .selected_text(row.exe_label(&row.exe))
            .width(width)
            .show_ui(ui, |ui| {
                for exe in &row.exes {
                    ui.selectable_value(&mut selected, exe.clone(), row.exe_label(exe));
                }
            })
            .response
            .on_hover_text(row.exe.display().to_string());
    });
    if selected != row.exe {
        row.exe = selected;
        *changed = true;
    }
}

fn status_cell(ui: &mut egui::Ui, row: &Row) {
    let (text, color) = status_text(&row.status);
    ui.horizontal(|ui| {
        ui.label(RichText::new(text).color(color));
        if !row.warnings.is_empty() {
            let lines: Vec<String> = row.warnings.iter().map(warning_text).collect();
            ui.label(RichText::new("⚠").color(ORANGE))
                .on_hover_text(lines.join("\n"));
        }
    });
}

/// Shows the Art cell of an importable row: how many slots the import fills. Returns true
/// when it is clicked.
fn art_cell(ui: &mut egui::Ui, row: &Row, selected: bool, enabled: bool) -> bool {
    if !row.can_check() {
        ui.label("");
        return false;
    }
    let (text, hover) = match &row.art {
        Some(choice) => {
            let filled = choice.images.len();
            let color = if filled == ArtKind::ALL.len() {
                GREEN
            } else {
                ORANGE
            };
            let missing: Vec<&str> = ArtKind::ALL
                .iter()
                .filter(|k| choice.image(**k).is_none())
                .map(|k| k.label())
                .collect();
            let mut hover = format!("Art from \"{}\"", choice.game.name);
            if !missing.is_empty() {
                hover.push_str(&format!("\nEmpty: {}", missing.join(", ")));
            }
            (
                RichText::new(format!("{filled}/{}", ArtKind::ALL.len())).color(color),
                hover,
            )
        }
        None => (
            RichText::new("auto").color(Color32::GRAY),
            "Top SteamGridDB match".to_owned(),
        ),
    };
    ui.add_enabled(enabled, egui::Button::new(text).small().selected(selected))
        .on_hover_text(format!("{hover}\nClick to choose art"))
        .on_disabled_hover_text("Set a SteamGridDB API key in Settings")
        .clicked()
}

/// Returns one line on the outcome of replacing art in the art panel.
fn replace_summary(result: &Result<ArtReport, String>) -> String {
    let report = match result {
        Ok(report) => report,
        Err(err) => return format!("Failed: {err}"),
    };
    let mut saved = Vec::new();
    let mut failed = Vec::new();
    for (kind, outcome) in &report.images {
        match outcome {
            ArtOutcome::Failed(reason) => failed.push(format!("{} ({reason})", kind.label())),
            _ => saved.push(kind.label()),
        }
    }
    let mut parts = Vec::new();
    if !saved.is_empty() {
        parts.push(format!("Replaced {}.", saved.join(", ")));
    }
    if !failed.is_empty() {
        parts.push(format!("Failed: {}.", failed.join(", ")));
    }
    parts.join(" ")
}

fn status_text(status: &Status) -> (String, Color32) {
    match status {
        Status::New => ("New".into(), GREEN),
        Status::AlreadyImported { name } => {
            (format!("Already imported as \"{name}\""), Color32::GRAY)
        }
        Status::DuplicateInBatch => ("Listed twice".into(), Color32::GRAY),
        Status::SteamGame { name } => (format!("Steam game: {name}"), BLUE),
        Status::NotAFile => ("Not a file".into(), RED),
        Status::NoExecutable => ("No executable found".into(), Color32::GRAY),
    }
}

fn warning_text(warning: &Warning) -> String {
    match warning {
        Warning::NameInUse { exe } => format!("A shortcut with this name already points to {exe}"),
        Warning::SteamGame { name } => format!("Inside the folder of Steam game \"{name}\""),
        Warning::FlatpakAccess { dir } => format!(
            "Flatpak Steam needs access to this folder:\nflatpak override --user --filesystem=\"{}\" com.valvesoftware.Steam",
            dir.display()
        ),
    }
}

fn art_summary(art: &steamshelve_core::art::ArtReport) -> String {
    if let Some(error) = &art.error {
        return format!("Art: {error}");
    }
    let parts: Vec<String> = art
        .images
        .iter()
        .map(|(kind, outcome)| {
            let state = match outcome {
                ArtOutcome::Saved(_) => "saved".to_owned(),
                ArtOutcome::Exists(_) => "kept existing".to_owned(),
                ArtOutcome::NotFound => "none".to_owned(),
                ArtOutcome::Failed(reason) => format!("failed ({reason})"),
            };
            format!("{} {state}", kind.label())
        })
        .collect();
    format!(
        "Art from \"{}\": {}",
        art.matched.as_deref().unwrap_or("?"),
        parts.join(", ")
    )
}

#[cfg(test)]
mod layout_check;

mod touch;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excluded_rows_cannot_be_selected_or_imported() {
        let mut rows = [Row {
            folder: None,
            game_dir: None,
            exes: vec!["/games/game.exe".into()],
            exe: "/games/game.exe".into(),
            name: "Game".into(),
            checked: true,
            excluded: true,
            touched: false,
            status: Status::New,
            warnings: Vec::new(),
            title: None,
            sorted_name: String::new(),
            art: None,
        }];
        assert!(!rows[0].can_check());
        assert!(!rows[0].will_import());
        rows[0].checked = false;
        rows[0].excluded = false;
        assert!(rows[0].can_check());
    }
}
