//! Save sync in the GUI: the Saves column state, the Saves panel and the conflict window
//! of the `run` wrapper.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use eframe::egui::{self, Color32, RichText};
use steamshelve_core::cloud;
use steamshelve_core::launch::SyncWrapper;
use steamshelve_core::saves::{self, Manifest, ShortcutSaves};
use steamshelve_core::sync::{
    self, Action, Backup, Check, GameInfo, LocalGame, RevisionInfo, Side, SyncSetup,
};
use steamshelve_core::sync_log;

pub const GREEN: Color32 = Color32::from_rgb(90, 180, 100);
pub const ORANGE: Color32 = Color32::from_rgb(230, 150, 60);
pub const RED: Color32 = Color32::from_rgb(220, 90, 90);
pub const YELLOW: Color32 = Color32::from_rgb(230, 194, 60);

/// The Saves column state of one shortcut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveState {
    Off,
    /// The cloud state is being read.
    Checking,
    /// The game runs through the `run` wrapper; it syncs when the game exits.
    Playing,
    /// Sync is on here, but the launch options lack the wrapper, so launches do not sync.
    NotSaved,
    /// Sync is on and there are no save files yet.
    LaunchOnce,
    Synced,
    /// Local saves changed and are not uploaded yet.
    Queued,
    /// The cloud has newer saves; the next launch downloads them.
    CloudNewer,
    Conflict,
    /// A launcher with its own cloud saves.
    Launcher,
    /// The last check failed, for example while offline.
    Failed(String),
}

impl SaveState {
    pub fn from_check(check: &Result<Check, String>) -> Self {
        match check {
            Ok(check) => match check.action {
                Action::NoSaves => Self::LaunchOnce,
                Action::Synced => Self::Synced,
                Action::Upload => Self::Queued,
                Action::Download => Self::CloudNewer,
                Action::Conflict => Self::Conflict,
            },
            Err(err) => Self::Failed(err.clone()),
        }
    }

    pub fn label(&self) -> (&'static str, Color32) {
        match self {
            Self::Off => ("Off", Color32::GRAY),
            Self::Checking => ("Checking…", Color32::GRAY),
            Self::Playing => ("Playing", GREEN),
            Self::NotSaved => ("☁ missing", ORANGE),
            Self::LaunchOnce => ("Launch once", YELLOW),
            Self::Synced => ("Synced", GREEN),
            Self::Queued => ("Queued", YELLOW),
            Self::CloudNewer => ("Cloud newer", YELLOW),
            Self::Conflict => ("Conflict", RED),
            Self::Launcher => ("Launcher", Color32::GRAY),
            Self::Failed(_) => ("Not checked", ORANGE),
        }
    }

    pub fn hover(&self) -> String {
        match self {
            Self::Off => "Save sync is off. Click to set it up.".into(),
            Self::Checking => "Reading the cloud state…".into(),
            Self::Playing => "The game is running. Its saves sync when it exits.".into(),
            Self::NotSaved => {
                "Launches from Steam do not sync. Add ☁ in the Saves panel, then Save.".into()
            }
            Self::LaunchOnce => "No save files yet. Launch the game once.".into(),
            Self::Synced => "This device and the cloud have the same saves.".into(),
            Self::Queued => "The saves changed here and are uploaded on the next sync.".into(),
            Self::CloudNewer => "The cloud has newer saves; the next launch downloads them.".into(),
            Self::Conflict => {
                "The saves changed here and in the cloud. Pick a side in the Saves panel.".into()
            }
            Self::Launcher => "This launcher syncs its games' saves itself.".into(),
            Self::Failed(err) => format!("The cloud could not be read: {err}"),
        }
    }

    pub fn needs_attention(&self) -> bool {
        matches!(self, Self::Queued | Self::Conflict | Self::Failed(_))
    }
}

/// What the app knows about save sync on this device.
#[derive(Default)]
pub struct SyncView {
    /// Games synced on this device, by sync ID.
    pub local: HashMap<String, LocalGame>,
    /// The last check of each local game.
    pub checks: HashMap<String, Result<Check, String>>,
    /// Games being checked or synced.
    pub busy: HashSet<String>,
    /// Games a `run` wrapper is playing.
    pub playing: HashSet<String>,
    pub log: SyncLog,
}

/// The sync log (`run.log`) as the app last read it.
#[derive(Default)]
pub struct SyncLog {
    entries: Vec<sync_log::Entry>,
    seen: Option<jiff::Timestamp>,
    modified: Option<std::time::SystemTime>,
    pub open: bool,
    problems_only: bool,
}

impl SyncLog {
    /// Reads the log again when the file changed since the last read.
    pub fn reload(&mut self) {
        let Some(dir) = sync::data_dir() else {
            return;
        };
        let modified = std::fs::metadata(sync_log::log_path(&dir))
            .and_then(|m| m.modified())
            .ok();
        if modified.is_some() && modified == self.modified {
            return;
        }
        self.modified = modified;
        self.entries = sync_log::read(&dir);
        self.seen = sync_log::seen(&dir);
    }

    /// Returns the warnings and errors the user has not seen.
    pub fn unseen(&self) -> Vec<&sync_log::Entry> {
        sync_log::unseen_problems(&self.entries, self.seen)
    }

    /// Opens the log window and marks every entry as seen.
    pub fn show(&mut self) {
        self.open = true;
        if let (Some(dir), Some(time)) = (
            sync::data_dir(),
            self.entries.iter().rev().find_map(|e| e.time),
        ) {
            sync_log::mark_seen(&dir, time);
            self.seen = Some(time);
        }
    }

    /// Returns the newest `n` entries of game `id`, newest first.
    fn recent(&self, id: &str, n: usize) -> Vec<&sync_log::Entry> {
        self.entries
            .iter()
            .rev()
            .filter(|e| e.sync_id.as_deref() == Some(id))
            .take(n)
            .collect()
    }

    /// Shows the log window. `names` maps sync IDs to game names.
    pub fn window(&mut self, ctx: &egui::Context, names: &HashMap<String, LocalGame>) {
        let mut open = self.open;
        egui::Window::new("Sync log")
            .open(&mut open)
            .default_size([620.0, 420.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.problems_only, "Warnings and errors only");
                    if let Some(dir) = sync::data_dir()
                        && crate::layout::small_button(ui, "Open folder").clicked()
                    {
                        let _ = open_folder(&dir);
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let shown = self
                        .entries
                        .iter()
                        .rev()
                        .filter(|e| !self.problems_only || e.level >= sync_log::Level::Warning);
                    let mut any = false;
                    for entry in shown {
                        any = true;
                        let game = entry
                            .sync_id
                            .as_deref()
                            .map(|id| names.get(id).map_or(id, |g| g.name.as_str()));
                        entry_ui(ui, entry, game);
                    }
                    if !any {
                        ui.label(RichText::new("No entries").color(Color32::GRAY));
                    }
                });
            });
        self.open = open;
    }
}

/// Shows one log entry: time, game and message, colored by level.
fn entry_ui(ui: &mut egui::Ui, entry: &sync_log::Entry, game: Option<&str>) {
    let color = match entry.level {
        sync_log::Level::Info => ui.visuals().text_color(),
        sync_log::Level::Warning => ORANGE,
        sync_log::Level::Error => RED,
    };
    let time = entry
        .time
        .map(|t| short_time(&t.to_string()))
        .unwrap_or_default();
    let game = game.map(|g| format!("{g} · ")).unwrap_or_default();
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(time).color(Color32::GRAY));
        ui.label(RichText::new(format!("{game}{}", entry.message)).color(color));
    });
}

impl SyncView {
    /// Returns the game synced here for a shortcut: the one its `wrapper` names, else the
    /// one turned on for its `app_id`.
    pub fn linked(&self, wrapper: Option<&SyncWrapper>, app_id: u32) -> Option<&LocalGame> {
        match wrapper {
            Some(w) => self.local.get(&w.sync_id),
            None => self.local.values().find(|g| g.app_id == Some(app_id)),
        }
    }

    /// Returns the state of the shortcut `app_id` with `wrapper` in its launch options.
    pub fn state(&self, wrapper: Option<&SyncWrapper>, launcher: bool, app_id: u32) -> SaveState {
        match self.linked(wrapper, app_id) {
            Some(_) if wrapper.is_none() => SaveState::NotSaved,
            Some(game) => self.game_state(&game.sync_id),
            None if launcher && wrapper.is_none() => SaveState::Launcher,
            None => SaveState::Off,
        }
    }

    /// Returns the state of the game `id` synced here.
    pub fn game_state(&self, id: &str) -> SaveState {
        match self.checks.get(id) {
            _ if self.playing.contains(id) => SaveState::Playing,
            _ if self.busy.contains(id) => SaveState::Checking,
            Some(check) => SaveState::from_check(check),
            None => SaveState::Checking,
        }
    }
}

/// The shortcut the Saves panel shows.
#[derive(Clone)]
pub struct ShortcutInfo {
    pub app_id: u32,
    pub name: String,
    pub exe: String,
    pub start_dir: String,
    pub wrapper: Option<SyncWrapper>,
    pub launcher: bool,
}

/// Work the Saves panel asks the app for.
pub enum SavesAction {
    Close,
    /// Open the sync log window.
    OpenLog,
    TurnOn {
        sync_id: String,
        info: GameInfo,
        local_paths: Vec<PathBuf>,
        keep: Side,
    },
    TurnOff(String),
    /// Use this save folder for the game on this device.
    ChangeFolder(String, PathBuf),
    /// Stage the wrapper for this sync ID in the shortcut's launch options.
    AddWrapper(String),
    SyncNow(String),
    Resolve(String, Side),
    RestoreBackup(String, PathBuf),
    RestoreRevision(String, u64),
    /// Pick a save folder.
    Browse(PathBuf),
    Discover {
        folders: Box<saves::Folders>,
        names: Vec<String>,
        since: Option<std::time::SystemTime>,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
        scan_id: u64,
    },
    /// List the cloud games.
    LoadCloudGames,
    /// List the cloud revisions of this game.
    LoadRevisions(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CloudChoice {
    New,
    Existing(String),
}

pub struct SavesPanel {
    pub key: String,
    pub app_id: u32,
    /// A save folder the user picked; replaces the save list's paths.
    pub picked: Option<PathBuf>,
    pub discovery: crate::save_discovery_ui::Discovery,
    cloud_choice: Option<CloudChoice>,
    use_cloud_paths: bool,
    pub cloud_loading: bool,
    keep: Side,
    pub cloud_games: Option<Result<BTreeMap<String, GameInfo>, String>>,
    pub revisions: Option<(String, Result<Vec<RevisionInfo>, String>)>,
    /// Shown while a turn-on, sync or restore runs.
    pub working: Option<String>,
    /// Sync ID of the sync, resolve or restore this panel started; its result is shown
    /// here, results of other games are not.
    pub job: Option<String>,
    /// Save paths and the number of files found in them.
    file_count: Option<(Vec<PathBuf>, usize)>,
    /// Local backups of a game; `None` reads them again.
    pub backups: Option<(String, Result<Vec<Backup>, String>)>,
    pub message: Option<(String, Color32)>,
}

impl SavesPanel {
    pub fn new(key: String, app_id: u32) -> Self {
        Self {
            key,
            app_id,
            picked: None,
            discovery: Default::default(),
            cloud_choice: None,
            use_cloud_paths: true,
            cloud_loading: false,
            keep: Side::Cloud,
            cloud_games: None,
            revisions: None,
            working: None,
            job: None,
            file_count: None,
            backups: None,
            message: None,
        }
    }

    pub fn is_for(&self, key: &str, app_id: u32) -> bool {
        self.key == key && self.app_id == app_id
    }

    /// Shows the panel for `shortcut`. `manifest` is `None` until the save list loads;
    /// `setup` is `None` when no store is set up.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        shortcut: &ShortcutInfo,
        view: &SyncView,
        manifest: Option<&Manifest>,
        setup: Option<&SyncSetup>,
        steam_root: &Path,
    ) -> Option<SavesAction> {
        let mut action = None;
        ui.add_space(6.0);
        // The touch page shows the name and Back.
        if !crate::layout::touch(ui) {
            ui.horizontal(|ui| {
                ui.heading(&shortcut.name);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if crate::table::cross_button(ui, true)
                        .on_hover_text("Close")
                        .clicked()
                    {
                        action = Some(SavesAction::Close);
                    }
                });
            });
            ui.label(RichText::new(&shortcut.exe).small().color(Color32::GRAY));
        }
        ui.add_space(6.0);
        if let Some(text) = &self.working {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(text);
            });
        }
        if let Some((text, color)) = &self.message {
            error_label(ui, text, |t| RichText::new(t).color(*color));
        }

        if shortcut.launcher && shortcut.wrapper.is_none() {
            ui.label(SaveState::Launcher.hover());
            return action;
        }
        let Some(setup) = setup else {
            ui.label("Set up save sync in Settings first.");
            return action;
        };

        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                let local = view.linked(shortcut.wrapper.as_ref(), shortcut.app_id);
                let a = match local {
                    Some(game) => self.synced_ui(ui, game, shortcut, view, setup, steam_root),
                    None => self.turn_on_ui(ui, shortcut, manifest, steam_root),
                };
                if a.is_some() {
                    action = a;
                }
            });
        action
    }

    /// Returns the number of save files in `paths`, read again only when `paths` change.
    fn count_files(&mut self, paths: &[PathBuf]) -> usize {
        match &self.file_count {
            Some((cached, n)) if cached == paths => *n,
            _ => {
                let n = sync::save_files(paths).map(|f| f.len()).unwrap_or(0);
                self.file_count = Some((paths.to_vec(), n));
                n
            }
        }
    }

    /// Forgets the cached file count, backups, revisions, cloud games and cloud game
    /// choice, so they are read again.
    pub fn refresh(&mut self) {
        self.file_count = None;
        self.backups = None;
        self.revisions = None;
        self.cloud_games = None;
        self.cloud_choice = None;
    }

    fn turn_on_ui(
        &mut self,
        ui: &mut egui::Ui,
        shortcut: &ShortcutInfo,
        manifest: Option<&Manifest>,
        steam_root: &Path,
    ) -> Option<SavesAction> {
        let mut action = None;
        let cloud_label = section(ui, "Cloud");
        let ready = matches!(self.cloud_games, Some(Ok(_)));
        let games = self
            .cloud_games
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .cloned()
            .unwrap_or_default();
        if let Some(Err(error)) = &self.cloud_games {
            error_label(ui, &format!("Cannot list the cloud games: {error}"), |t| {
                RichText::new(t).color(ORANGE)
            });
            if !self.cloud_loading && ui.button("Retry").clicked() {
                action = Some(SavesAction::LoadCloudGames);
            }
        } else if !ready {
            ui.label("Loading cloud games…");
        }
        if ready {
            let name_key = steamshelve_core::plan::normalize_name(&shortcut.name);
            let choice = self.cloud_choice.get_or_insert_with(|| {
                games
                    .iter()
                    .find(|(_, g)| steamshelve_core::plan::normalize_name(&g.name) == name_key)
                    .map_or(CloudChoice::New, |(id, _)| {
                        CloudChoice::Existing(id.clone())
                    })
            });
            let selected = match choice {
                CloudChoice::New => "New cloud game".to_owned(),
                CloudChoice::Existing(id) => format!("Cloud game {id}"),
            };
            let reload = ui
                .horizontal(|ui| {
                    egui::ComboBox::from_id_salt("cloud-game")
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(choice, CloudChoice::New, "New cloud game");
                            for (id, game) in &games {
                                ui.selectable_value(
                                    choice,
                                    CloudChoice::Existing(id.clone()),
                                    format!("{id} ({})", game.name),
                                );
                            }
                        })
                        .response
                        .labelled_by(cloud_label.id);
                    ui.button("Refresh").clicked()
                })
                .inner;
            if reload {
                self.cloud_games = None;
                self.cloud_choice = None;
            }
        }
        let choice = self.cloud_choice.clone().unwrap_or(CloudChoice::New);
        let cloud_game = match &choice {
            CloudChoice::Existing(id) => games.get(id),
            CloudChoice::New => None,
        };
        let from_cloud = self.picked.is_none()
            && self.discovery.title.is_none()
            && self.use_cloud_paths
            && cloud_game.is_some();
        if cloud_game.is_some() && !from_cloud && ui.button("Use cloud paths").clicked() {
            self.use_cloud_paths = true;
            self.picked = None;
            self.discovery.title = None;
        }

        section(ui, "Save locations");
        if self.discovery.title_ui(ui, manifest) {
            self.use_cloud_paths = false;
            self.picked = None;
        }
        let exe = Path::new(&shortcut.exe);
        let title = self
            .discovery
            .title
            .clone()
            .unwrap_or_else(|| shortcut.name.clone());
        let base = manifest
            .and_then(|m| {
                m.find(&title)
                    .or_else(|| cloud_game.and_then(|g| m.find(&g.name)))
            })
            .map(|game| saves::base_dir(game, exe, Path::new(&shortcut.start_dir)))
            .unwrap_or_else(|| PathBuf::from(&shortcut.start_dir));
        let folders = saves::shortcut_folders(exe, base, shortcut.app_id, steam_root);
        let found = if let Some(path) = &self.picked {
            Some(ShortcutSaves {
                title: None,
                cloud_paths: vec![folders.unresolve(path)],
                local_paths: vec![path.clone()],
            })
        } else if from_cloud {
            cloud_game.and_then(|game| {
                saves::resolve_cloud_paths(&folders, &game.save_paths)
                    .filter(|paths| !paths.is_empty())
                    .map(|paths| ShortcutSaves {
                        title: None,
                        cloud_paths: game.save_paths.clone(),
                        local_paths: paths,
                    })
            })
        } else {
            manifest.and_then(|m| {
                saves::find_for_shortcut(
                    m,
                    &title,
                    exe,
                    Path::new(&shortcut.start_dir),
                    shortcut.app_id,
                    steam_root,
                )
            })
        };
        if let Some(found) = &found {
            ui.label(if from_cloud {
                "From the cloud game".to_owned()
            } else {
                found.title.as_ref().map_or_else(
                    || "Selected location".into(),
                    |t| format!("From the save list: {t}"),
                )
            });
            for path in &found.local_paths {
                ui.add(egui::Label::new(RichText::new(path.display().to_string()).small()).wrap());
            }
            let files = self.count_files(&found.local_paths);
            ui.label(RichText::new(file_count_text(files)).color(Color32::GRAY));
        } else if manifest.is_none() {
            ui.label("Save list is loading");
        } else {
            ui.label(if from_cloud {
                "Cloud paths need a local location. Choose one below."
            } else {
                "No save paths found. Search by title or choose a location."
            });
        }
        if (self.picked.is_some() || from_cloud) && ui.button("Use save list paths").clicked() {
            self.picked = None;
            self.use_cloud_paths = false;
        }
        let names = saves::discovery::search_names(&title, &folders.base, exe);
        if let Some(a) = self
            .discovery
            .ui(ui, &folders, names, &mut self.picked, "Browse…", None)
        {
            action = Some(a);
        }
        let local_files = found
            .as_ref()
            .is_some_and(|f| self.count_files(&f.local_paths) > 0);
        if let CloudChoice::Existing(id) = choice.clone() {
            if let (Some(found), Some(game)) = (&found, games.get(&id))
                && game.save_paths.len() != found.local_paths.len()
            {
                ui.colored_label(
                    ORANGE,
                    format!(
                        "The cloud game has {}; this device found {}. Choose New cloud game to sync these.",
                        crate::table::count(game.save_paths.len(), "save path"),
                        found.local_paths.len()
                    ),
                );
            }
            if local_files {
                ui.label("If the saves differ, keep:");
                ui.radio_value(&mut self.keep, Side::Cloud, "The cloud saves");
                ui.radio_value(&mut self.keep, Side::Local, "This device's saves");
                ui.label(
                    RichText::new("The copy you do not keep is backed up first.")
                        .small()
                        .color(Color32::GRAY),
                );
            }
        }

        ui.add_space(8.0);
        let can = ready
            && found.as_ref().is_some_and(|f| {
                cloud_game.is_none_or(|g| g.save_paths.len() == f.local_paths.len())
            })
            && self.working.is_none();
        if ui
            .add_enabled(
                can,
                egui::Button::new(RichText::new("Turn on sync").strong()),
            )
            .clicked()
            && let Some(found) = found
        {
            let (sync_id, info) = match choice.clone() {
                CloudChoice::Existing(id) => {
                    let info = games.get(&id).cloned().unwrap_or(GameInfo {
                        name: shortcut.name.clone(),
                        save_paths: found.cloud_paths.clone(),
                    });
                    (id, info)
                }
                CloudChoice::New => {
                    let taken: BTreeSet<String> = games.keys().cloned().collect();
                    let info = GameInfo {
                        name: shortcut.name.clone(),
                        save_paths: found.cloud_paths.clone(),
                    };
                    (sync::new_sync_id(&shortcut.name, &taken), info)
                }
            };
            action = Some(SavesAction::TurnOn {
                sync_id,
                info,
                local_paths: found.local_paths,
                keep: self.keep,
            });
        }
        ui.label(
            RichText::new(
                "Each launch from Steam downloads the saves first and uploads them after the game. Save writes it to Steam.",
            )
            .small()
            .color(Color32::GRAY),
        );
        if action.is_none() && self.cloud_games.is_none() && !self.cloud_loading {
            action = Some(SavesAction::LoadCloudGames);
        }
        action
    }

    fn synced_ui(
        &mut self,
        ui: &mut egui::Ui,
        game: &LocalGame,
        shortcut: &ShortcutInfo,
        view: &SyncView,
        setup: &SyncSetup,
        steam_root: &Path,
    ) -> Option<SavesAction> {
        let mut action = None;
        let id = &game.sync_id;
        if shortcut.wrapper.is_none() {
            ui.colored_label(ORANGE, SaveState::NotSaved.hover());
            if ui.button("Add ☁ to the launch options").clicked() {
                action = Some(SavesAction::AddWrapper(id.clone()));
            }
        }
        let state = view.game_state(id);
        section(ui, "State");
        let (label, color) = state.label();
        ui.horizontal(|ui| {
            ui.label(RichText::new(label).color(color));
            if let Some(Ok(check)) = view.checks.get(id)
                && let Some(cloud) = &check.cloud
            {
                ui.label(
                    RichText::new(format!(
                        "· revision {} from {}, {}",
                        cloud.revision,
                        cloud.device,
                        short_time(&cloud.time)
                    ))
                    .color(Color32::GRAY),
                );
            }
        });
        if !crate::layout::touch(ui) || state.needs_attention() {
            error_label(ui, &state.hover(), |t| {
                RichText::new(t).small().color(Color32::GRAY)
            });
        }
        if !crate::layout::touch(ui) {
            ui.label(RichText::new(format!("Cloud game {id}")).small());
        }
        let idle = self.working.is_none() && !view.busy.contains(id) && !view.playing.contains(id);
        if state == SaveState::Conflict {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(idle, egui::Button::new("Keep this device's saves"))
                    .clicked()
                {
                    action = Some(SavesAction::Resolve(id.clone(), Side::Local));
                }
                if ui
                    .add_enabled(idle, egui::Button::new("Use the cloud saves"))
                    .clicked()
                {
                    action = Some(SavesAction::Resolve(id.clone(), Side::Cloud));
                }
            });
        } else if ui
            .add_enabled(idle, egui::Button::new("Sync now"))
            .clicked()
        {
            action = Some(SavesAction::SyncNow(id.clone()));
        }

        if !crate::layout::touch(ui)
            && let Some(a) = recent_activity(ui, view, id)
        {
            action = Some(a);
        }

        section(ui, "Save folder");
        for path in &game.save_paths {
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(RichText::new(path.display().to_string()).small()).wrap());
            });
        }
        ui.horizontal(|ui| {
            if let Some(dir) = game.save_paths.first().and_then(|p| open_target(p))
                && crate::layout::small_button(ui, "Open").clicked()
            {
                let _ = open_folder(&dir);
            }
        });
        if game.save_paths.len() == 1 && idle {
            let folders = saves::shortcut_folders(
                Path::new(&shortcut.exe),
                PathBuf::from(&shortcut.start_dir),
                shortcut.app_id,
                steam_root,
            );
            let names = saves::discovery::search_names(
                &shortcut.name,
                &folders.base,
                Path::new(&shortcut.exe),
            );
            if let Some(a) = self.discovery.ui(
                ui,
                &folders,
                names,
                &mut self.picked,
                "Change…",
                game.save_paths.first().map(PathBuf::as_path),
            ) {
                action = Some(a);
            }
        }
        if let Some(folder) = self.picked.clone() {
            ui.label("New location:");
            ui.add(egui::Label::new(RichText::new(folder.display().to_string()).small()).wrap());
            let paths = [folder.clone()];
            let files = self.count_files(&paths);
            ui.label(
                RichText::new(format!(
                    "{}. The next sync asks which saves to keep when they differ from the cloud.",
                    file_count_text(files)
                ))
                .small()
                .color(Color32::GRAY),
            );
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(idle, egui::Button::new("Use this location"))
                    .clicked()
                {
                    action = Some(SavesAction::ChangeFolder(id.clone(), folder));
                }
                if ui.button("Cancel").clicked() {
                    self.picked = None;
                }
            });
        }

        if crate::layout::touch(ui)
            && let Some(a) = recent_activity(ui, view, id)
        {
            action = Some(a);
        }

        section(ui, &format!("Local backups · newest {}", setup.keep));
        if self.backups.as_ref().is_none_or(|(bid, _)| bid != id) {
            let list = setup.syncer().backups(id).map_err(|e| e.to_string());
            self.backups = Some((id.clone(), list));
        }
        match self
            .backups
            .as_ref()
            .map(|(_, list)| list)
            .expect("set above")
        {
            Ok(backups) if backups.is_empty() => {
                ui.label(RichText::new("None yet.").small());
            }
            Ok(backups) => {
                if let Some(a) = backups_ui(ui, id, backups, idle) {
                    action = Some(a);
                }
            }
            Err(err) => {
                error_label(ui, err, |t| RichText::new(t).color(ORANGE));
            }
        }

        section(ui, &format!("Cloud versions · newest {}", setup.keep));
        match &self.revisions {
            Some((rid, Ok(revisions))) if rid == id => {
                egui::Grid::new("revisions").striped(true).show(ui, |ui| {
                    for (i, rev) in revisions.iter().enumerate() {
                        ui.label(format!("{} · {}", rev.revision, short_time(&rev.time)));
                        ui.label(RichText::new(&rev.device).color(Color32::GRAY));
                        if i == 0 {
                            ui.label(RichText::new("current").small().color(Color32::GRAY));
                        } else if ui
                            .add_enabled(idle, egui::Button::new("Restore").small())
                            .clicked()
                        {
                            action = Some(SavesAction::RestoreRevision(id.clone(), rev.revision));
                        }
                        ui.end_row();
                    }
                });
            }
            Some((rid, Err(err))) if rid == id => {
                error_label(ui, err, |t| RichText::new(t).color(ORANGE));
            }
            _ => {
                action = Some(SavesAction::LoadRevisions(id.clone()));
                self.revisions = Some((id.clone(), Ok(Vec::new())));
            }
        }
        ui.label(
            RichText::new("The current saves are backed up first.")
                .small()
                .color(Color32::GRAY),
        );

        ui.add_space(10.0);
        if ui
            .add_enabled(idle, egui::Button::new("Turn off sync"))
            .clicked()
        {
            action = Some(SavesAction::TurnOff(id.clone()));
        }
        ui.label(
            RichText::new(
                "Removes ☁ from the launch options. Local saves and cloud versions stay.",
            )
            .small()
            .color(Color32::GRAY),
        );
        action
    }
}

/// Returns the save file count as text, as in `No save files here yet`.
fn recent_activity(ui: &mut egui::Ui, view: &SyncView, id: &str) -> Option<SavesAction> {
    section(ui, "Recent activity");
    let recent = view.log.recent(id, 3);
    if recent.is_empty() {
        ui.label(
            RichText::new("Nothing logged yet")
                .small()
                .color(Color32::GRAY),
        );
    }
    for entry in recent {
        entry_ui(ui, entry, None);
    }
    if crate::layout::small_button(ui, "Sync log…").clicked() {
        return Some(SavesAction::OpenLog);
    }

    None
}

fn file_count_text(files: usize) -> String {
    match files {
        0 => "No save files here yet".to_owned(),
        1 => "1 save file here".to_owned(),
        n => format!("{n} save files here"),
    }
}

fn backups_ui(ui: &mut egui::Ui, id: &str, backups: &[Backup], idle: bool) -> Option<SavesAction> {
    let mut action = None;
    egui::Grid::new("save-backups")
        .striped(true)
        .show(ui, |ui| {
            for backup in backups {
                let stamp = backup
                    .path
                    .file_stem()
                    .map(|s| backup_label(&s.to_string_lossy()))
                    .unwrap_or_default();
                ui.label(stamp);
                ui.label(RichText::new(&backup.reason).color(Color32::GRAY));
                if ui
                    .add_enabled(idle, egui::Button::new("Restore").small())
                    .clicked()
                {
                    action = Some(SavesAction::RestoreBackup(
                        id.to_owned(),
                        backup.path.clone(),
                    ));
                }
                ui.end_row();
            }
        });
    action
}

/// Formats a backup name `YYYYmmdd-HHMMSS-mmm` as `YYYY-mm-dd HH:MM`.
fn backup_label(stem: &str) -> String {
    let b = stem.as_bytes();
    if b.len() < 13 || !stem.is_char_boundary(13) {
        return stem.to_owned();
    }
    format!(
        "{}-{}-{} {}:{}",
        &stem[0..4],
        &stem[4..6],
        &stem[6..8],
        &stem[9..11],
        &stem[11..13]
    )
}

/// Formats an RFC 3339 time as a local `YYYY-mm-dd HH:MM`.
/// Returns what a sync did, for messages.
pub fn outcome_text(outcome: sync::Outcome) -> String {
    match outcome {
        sync::Outcome::NoSaves => "no save files yet".into(),
        sync::Outcome::Synced => "already in sync".into(),
        sync::Outcome::Uploaded(r) => format!("uploaded revision {r}"),
        sync::Outcome::Downloaded(r) => format!("downloaded revision {r}"),
        sync::Outcome::Conflict => "conflict; pick a side".into(),
    }
}

pub fn short_time(time: &str) -> String {
    time.parse::<jiff::Timestamp>()
        .map(|t| {
            t.to_zoned(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|_| time.to_owned())
}

/// Returns the folder to open for a save path: the path when it is a folder, else its
/// nearest existing ancestor.
fn open_target(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|p| p.is_dir() && !p.to_string_lossy().contains(['*', '?']))
        .map(Path::to_path_buf)
}

/// Opens `dir` in the file manager.
pub(crate) fn open_folder(dir: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    let program = "explorer";
    #[cfg(not(windows))]
    let program = "xdg-open";
    std::process::Command::new(program)
        .arg(dir)
        .spawn()
        .map(drop)
}

/// Shows where the value in an empty field's hint comes from. Use it under every field whose
/// hint is the value the setting uses.
pub fn used_note(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(format!("✔ {text}")).small().color(GREEN));
}

fn section(ui: &mut egui::Ui, title: &str) -> egui::Response {
    ui.add_space(8.0);
    let label = ui.label(RichText::new(title).strong());
    ui.separator();
    label
}

/// Shows the full error in touch layout and a short error with hover text on desktop.
pub fn error_label(
    ui: &mut egui::Ui,
    text: &str,
    style: impl Fn(String) -> RichText,
) -> egui::Response {
    if crate::layout::touch(ui) {
        return ui.add(egui::Label::new(style(text.to_owned())).wrap());
    }
    let short = brief_text(text);
    let response = ui.label(style(short.clone()));
    if short == text {
        response
    } else {
        response.on_hover_text(text)
    }
}

/// Returns `text` with the part after its first `: ` (as in `Sync now failed: …`)
/// replaced by [`cloud::brief`] of that part.
pub fn brief_text(text: &str) -> String {
    match text.split_once(": ") {
        Some((prefix, rest)) if cloud::brief(rest) != rest => {
            format!("{prefix}: {}", cloud::brief(rest))
        }
        _ => cloud::brief(text).to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use egui_kittest::{Harness, kittest::Queryable};

    fn shortcut(base: &Path) -> ShortcutInfo {
        ShortcutInfo {
            app_id: 123,
            name: "Unknown game".into(),
            exe: base.join("game.exe").display().to_string(),
            start_dir: base.display().to_string(),
            wrapper: None,
            launcher: false,
        }
    }

    #[test]
    fn cloud_paths_enable_an_unlisted_game_without_a_folder_picker() {
        let dir = tempfile::tempdir().unwrap();
        let shortcut = shortcut(dir.path());
        let manifest = Manifest::default();
        let mut panel = SavesPanel::new("test".into(), 123);
        panel.cloud_games = Some(Ok(BTreeMap::from([(
            "unknown-game".into(),
            GameInfo {
                name: shortcut.name.clone(),
                save_paths: vec!["<base>/Saves".into()],
            },
        )])));
        let mut harness = Harness::builder()
            .with_size(egui::vec2(500.0, 700.0))
            .build_ui_state(
                |ui, state: &mut (SavesPanel, Option<SavesAction>)| {
                    if let Some(action) =
                        state
                            .0
                            .turn_on_ui(ui, &shortcut, Some(&manifest), dir.path())
                    {
                        state.1 = Some(action);
                    }
                },
                (panel, None),
            );
        harness.get_by_label("Turn on sync").click();
        harness.run();
        let Some(SavesAction::TurnOn {
            local_paths, info, ..
        }) = &harness.state().1
        else {
            panic!("sync was not enabled");
        };
        assert_eq!(local_paths, &[dir.path().join("Saves")]);
        assert_eq!(info.save_paths, ["<base>/Saves"]);
    }

    #[test]
    fn refresh_loads_the_cloud_games_again() {
        let dir = tempfile::tempdir().unwrap();
        let shortcut = shortcut(dir.path());
        let manifest = Manifest::default();
        let mut panel = SavesPanel::new("test".into(), 123);
        panel.cloud_games = Some(Ok(BTreeMap::from([(
            "unknown-game".into(),
            GameInfo {
                name: shortcut.name.clone(),
                save_paths: vec!["<base>/Saves".into()],
            },
        )])));
        let mut harness = Harness::builder()
            .with_size(egui::vec2(500.0, 700.0))
            .build_ui_state(
                |ui, state: &mut (SavesPanel, Option<SavesAction>)| {
                    if let Some(action) =
                        state
                            .0
                            .turn_on_ui(ui, &shortcut, Some(&manifest), dir.path())
                    {
                        state.1 = Some(action);
                    }
                },
                (panel, None),
            );
        assert_eq!(
            harness.state().0.cloud_choice,
            Some(CloudChoice::Existing("unknown-game".into()))
        );
        harness.get_by_label("Refresh").click();
        harness.run();
        let (panel, action) = harness.state();
        assert!(panel.cloud_games.is_none());
        assert!(panel.cloud_choice.is_none());
        assert!(matches!(action, Some(SavesAction::LoadCloudGames)));

        let mut panel = SavesPanel::new("test".into(), 123);
        panel.cloud_games = Some(Ok(BTreeMap::new()));
        panel.cloud_choice = Some(CloudChoice::New);
        panel.refresh();
        assert!(panel.cloud_games.is_none());
        assert!(panel.cloud_choice.is_none());
    }

    #[test]
    fn selecting_a_save_list_title_keeps_the_shortcut_name() {
        let dir = tempfile::tempdir().unwrap();
        let shortcut = shortcut(dir.path());
        let manifest =
            saves::parse("Known Game:\n  files:\n    <base>/Slots:\n      tags: [save]\n").unwrap();
        let mut panel = SavesPanel::new("test".into(), 123);
        panel.cloud_games = Some(Ok(BTreeMap::new()));
        let mut harness = Harness::builder()
            .with_size(egui::vec2(500.0, 700.0))
            .build_ui_state(
                |ui, state: &mut (SavesPanel, Option<SavesAction>)| {
                    if let Some(action) =
                        state
                            .0
                            .turn_on_ui(ui, &shortcut, Some(&manifest), dir.path())
                    {
                        state.1 = Some(action);
                    }
                },
                (panel, None),
            );
        harness.get_by_label("Search save list").click();
        harness.run();
        harness.get_by_label("Game title").focus();
        harness.run();
        harness.get_by_label("Game title").type_text("Known");
        harness.run();
        harness.get_by_label("Known Game").click();
        harness.run();
        harness.get_by_label("Turn on sync").click();
        harness.run();
        let Some(SavesAction::TurnOn {
            local_paths, info, ..
        }) = &harness.state().1
        else {
            panic!("sync was not enabled");
        };
        assert_eq!(local_paths, &[dir.path().join("Slots")]);
        assert_eq!(info.name, shortcut.name);
    }

    #[test]
    #[ignore = "writes screenshots; needs STEAMSHELVE_LAYOUT_OUT"]
    fn layout_save_discovery() {
        let out = PathBuf::from(std::env::var_os("STEAMSHELVE_LAYOUT_OUT").unwrap());
        std::fs::create_dir_all(&out).unwrap();
        let game = out.join("game");
        std::fs::create_dir_all(&game).unwrap();
        let shortcut = shortcut(&game);
        let manifest =
            saves::parse("Known Game:\n  files:\n    <base>/Slots:\n      tags: [save]\n").unwrap();
        for width in [320.0, 500.0] {
            let mut panel = SavesPanel::new("test".into(), 123);
            panel.cloud_games = Some(Ok(BTreeMap::new()));
            panel.discovery.report = Some(saves::discovery::Report {
                candidates: vec![saves::discovery::Candidate {
                    path: game.join("Studio/Unknown Game/Saves"),
                    files: 2,
                    modified: Some(std::time::SystemTime::now()),
                }],
                ..Default::default()
            });
            let mut harness = Harness::builder()
                .with_size(egui::vec2(width, 800.0))
                .build_ui_state(
                    |ui, panel: &mut SavesPanel| {
                        panel.turn_on_ui(ui, &shortcut, Some(&manifest), &out);
                    },
                    panel,
                );
            harness.get_by_label("Search save list").click();
            harness.run();
            harness.get_by_label("Game title").focus();
            harness.run();
            harness.get_by_label("Game title").type_text("Known");
            harness.run();
            harness.get_by_label("Find save locations").click();
            harness.run();
            harness.run_steps(3);
            harness
                .render()
                .unwrap()
                .save(out.join(format!("save-discovery-{width}.png")))
                .unwrap();
        }
    }

    #[test]
    fn brief_text_keeps_the_prefix_and_the_advice() {
        let advice = "Sign-in expired. Sign in again in Settings → Save sync → Account.";
        let long = format!("Sync now failed: rclone sync failed: {advice} (token: x)");
        assert_eq!(brief_text(&long), format!("Sync now failed: {advice}"));
        assert_eq!(
            brief_text("Sync now failed: timeout"),
            "Sync now failed: timeout"
        );
    }
}
