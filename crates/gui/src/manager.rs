//! The Shortcuts tab: every shortcut of the user with its state, staged edits, relink,
//! duplicate removal, and the backups window.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{self, Color32, RichText};
use steamshelve_core::art::{self, ArtKind, ArtReport, SteamGridDb};
use steamshelve_core::launch::{self, Preset, PresetKind, SyncWrapper};
use steamshelve_core::manage::{self, Backup, Edit, Entry, MatchReason, RelinkCandidate, State};
use steamshelve_core::saves;
use steamshelve_core::scan::FoundGame;
use steamshelve_core::shortcuts::ShortcutsFile;

use crate::art_panel::Thumbs;
use crate::cards::{self, Card, Picture};
use crate::sync_ui::{SaveState, ShortcutInfo, SyncView};
use crate::table;
use crate::worker::Worker;

const GREEN: Color32 = Color32::from_rgb(90, 180, 100);
const ORANGE: Color32 = Color32::from_rgb(230, 150, 60);
const RED: Color32 = Color32::from_rgb(220, 90, 90);
const CHIP_FILL: Color32 = Color32::from_rgb(52, 64, 90);
const CHIP_TEXT: Color32 = Color32::from_rgb(207, 224, 255);
/// Narrowest the text part of the launch options field gets before chips are folded
/// into a `+N` chip.
const OPTIONS_TEXT_MIN_WIDTH: f32 = 60.0;
const YELLOW: Color32 = Color32::from_rgb(230, 194, 60);
/// List width below which the App ID and Last played columns are hidden.
const DETAILS_MIN_WIDTH: f32 = 1000.0;

/// The result of looking up a name on SteamGridDB.
#[derive(Clone, PartialEq, Eq)]
pub enum TitleCheck {
    /// The best match has exactly this name.
    Same,
    /// The best match has another title.
    Suggest(String),
    NoMatch,
    Failed(String),
}

impl TitleCheck {
    pub fn new(name: &str, found: Result<Option<String>, String>) -> Self {
        match found {
            Ok(Some(title)) if title == name.trim() => TitleCheck::Same,
            Ok(Some(title)) => TitleCheck::Suggest(title),
            Ok(None) => TitleCheck::NoMatch,
            Err(err) => TitleCheck::Failed(err),
        }
    }

    /// Returns the check of an art fetch: its matched title, or no match.
    fn from_art(name: &str, report: &ArtReport) -> Option<Self> {
        match (&report.matched, &report.error) {
            (Some(title), _) => Some(Self::new(name, Ok(Some(title.clone())))),
            (None, Some(_)) if report.no_match => Some(TitleCheck::NoMatch),
            (None, Some(err)) => Some(TitleCheck::Failed(err.clone())),
            (None, None) => None,
        }
    }
}

/// Shows the result of a name check next to a name field. Returns the suggested title
/// when the user clicks it.
pub fn title_check_ui(ui: &mut egui::Ui, check: &TitleCheck, enabled: bool) -> Option<String> {
    if crate::layout::touch(ui) {
        match check {
            TitleCheck::Suggest(title) => {
                return ui
                    .add_enabled(enabled, egui::Button::new(format!("Use {title}")))
                    .clicked()
                    .then(|| title.clone());
            }
            TitleCheck::NoMatch => {
                ui.colored_label(ORANGE, "No SteamGridDB match. Change the name.");
            }
            TitleCheck::Failed(error) => {
                ui.colored_label(RED, format!("SteamGridDB lookup failed: {error}"));
            }
            TitleCheck::Same => {
                ui.colored_label(GREEN, "Name matched");
            }
        }
        return None;
    }
    match check {
        TitleCheck::Same => {
            ui.label(RichText::new("✔").color(GREEN))
                .on_hover_text("SteamGridDB has a game with this name");
            None
        }
        TitleCheck::Suggest(title) => ui
            .add_enabled(enabled, egui::Button::new(format!("→ {title}")).small())
            .on_hover_text("Click to use SteamGridDB's title")
            .clicked()
            .then(|| title.clone()),
        TitleCheck::NoMatch => {
            ui.label(RichText::new("⚠").color(ORANGE))
                .on_hover_text("No SteamGridDB match, so art will be missing. Try another name.");
            None
        }
        TitleCheck::Failed(err) => {
            ui.label(RichText::new("⚠").color(RED))
                .on_hover_text(format!("SteamGridDB lookup failed: {err}"));
            None
        }
    }
}

/// Work the app performs for the tab.
pub enum Action {
    Save {
        delete_art: bool,
    },
    /// Close Steam, then save once it has exited.
    CloseSteamAndSave {
        delete_art: bool,
    },
    Restore(PathBuf),
    /// Pick a new executable for the shortcut with this key and app ID, starting in `dir`.
    BrowseExe {
        key: String,
        app_id: u32,
        dir: Option<PathBuf>,
    },
    OpenBackups,
    Refresh,
    /// Fetch missing art for these shortcuts: key, app ID, search name.
    FetchArt(Vec<(String, u32, String)>),
    /// Store these presets in the config file.
    SavePresets(Vec<Preset>),
    /// Open the art panel for the shortcut with this key and app ID.
    OpenArt {
        key: String,
        app_id: u32,
    },
    /// Open the Saves panel for the shortcut with this key and app ID.
    OpenSaves {
        key: String,
        app_id: u32,
    },
    /// Open the touch page of the shortcut with this key and app ID.
    OpenGame {
        key: String,
        app_id: u32,
    },
    /// Sync the games with these sync IDs.
    SyncNow(Vec<String>),
}

/// One line of the shortcuts table.
#[derive(Clone, Copy)]
enum Line {
    /// A state group header with its row count.
    Group(State, usize),
    /// The row at this index.
    Row(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Name,
    LastPlayed,
    State,
}

struct Row {
    entry: Entry,
    name: String,
    /// Staged new executable.
    exe: Option<PathBuf>,
    launch_options: String,
    /// Presets found in `launch_options`, as indices into the preset list.
    options_presets: Vec<usize>,
    /// `launch_options` without the save sync wrapper and the presets; the text field
    /// edits it.
    options_text: String,
    /// The save sync wrapper at the start of `launch_options`.
    sync: Option<SyncWrapper>,
    /// The shortcut starts a launcher with its own cloud saves.
    launcher: bool,
    /// Saving rewrites `exe` and `LaunchOptions` in this system's form
    /// (`manage::Entry::restore_command`).
    restore_command: bool,
    /// Staged new icon path.
    icon: Option<PathBuf>,
    remove: bool,
    candidates: Vec<RelinkCandidate>,
    /// Art slots with no file in `grid/`.
    art_missing: Vec<ArtKind>,
    /// The portrait file in `grid/`.
    portrait: Option<PathBuf>,
    /// The icon file in `grid/` when the `icon` field does not name an existing file.
    unused_icon: Option<PathBuf>,
    /// The name checked and the result.
    title: Option<(String, TitleCheck)>,
    /// The name used for sorting and search; updated when the name field loses focus, so
    /// a row does not move while its name is typed.
    sorted_name: String,
}

impl Row {
    fn new(entry: Entry) -> Self {
        Self {
            name: entry.name.clone(),
            sorted_name: entry.name.clone(),
            launch_options: entry.launch_options.clone(),
            options_presets: Vec::new(),
            options_text: String::new(),
            sync: None,
            launcher: saves::is_launcher(&entry.exe, &entry.launch_options),
            restore_command: entry.restore_command,
            entry,
            exe: None,
            icon: None,
            remove: false,
            candidates: Vec::new(),
            art_missing: Vec::new(),
            portrait: None,
            unused_icon: None,
            title: None,
        }
    }

    /// Reads which art slots have a file in `grid`.
    fn refresh_art(&mut self, grid: &Path) {
        self.art_missing = art::missing_kinds(grid, self.entry.app_id);
        self.portrait = art::slot_file(grid, self.entry.app_id, ArtKind::Portrait);
        self.unused_icon = art::unused_icon(grid, self.entry.app_id, &self.entry.icon);
    }

    /// Returns true when `grid/` has an icon that Steam does not show, because the `icon`
    /// field does not name it and no new icon is staged.
    fn icon_unlinked(&self) -> bool {
        self.unused_icon.is_some() && self.icon.is_none()
    }

    fn renamed(&self) -> bool {
        self.name.trim() != self.entry.name
    }

    /// Finds the save sync wrapper and the presets in `launch_options` again; call after
    /// `launch_options` or the preset list changes.
    fn split_options(&mut self, presets: &[Preset]) {
        let rest = launch::remove_sync(&self.launch_options);
        self.sync = launch::sync_wrapper(&self.launch_options).map(|(w, _)| w);
        let split = launch::split(&rest, presets);
        self.options_presets = split.presets;
        self.options_text = split.text;
    }

    /// Returns `options` with this row's save sync wrapper put back at the start.
    fn wrap(&self, options: String) -> String {
        match &self.sync {
            Some(w) => launch::add_sync(&options, &w.program, &w.sync_id),
            None => options,
        }
    }

    fn set_preset(&mut self, presets: &[Preset], index: usize, on: bool) {
        let rest = launch::remove_sync(&self.launch_options);
        self.launch_options = self.wrap(launch::set_preset(&rest, presets, index, on));
        self.split_options(presets);
    }

    /// Stages the save sync wrapper for `sync`, or its removal for `None`.
    fn set_sync(&mut self, presets: &[Preset], sync: Option<&SyncWrapper>) {
        self.launch_options = match sync {
            Some(w) => launch::add_sync(&self.launch_options, &w.program, &w.sync_id),
            None => launch::remove_sync(&self.launch_options),
        };
        self.split_options(presets);
    }

    fn options_changed(&self) -> bool {
        self.restore_command || self.launch_options != self.entry.launch_options
    }

    fn changed(&self) -> bool {
        self.remove
            || self.exe.is_some()
            || self.icon.is_some()
            || self.renamed()
            || self.options_changed()
    }

    fn revert(&mut self, presets: &[Preset]) {
        self.name.clone_from(&self.entry.name);
        self.sorted_name.clone_from(&self.entry.name);
        self.launch_options.clone_from(&self.entry.launch_options);
        self.split_options(presets);
        self.restore_command = false;
        self.exe = None;
        self.icon = None;
        self.remove = false;
    }

    /// Copies the staged edits of `old`, a row of the previously loaded file.
    fn take_staged(&mut self, old: &Row, presets: &[Preset]) {
        if old.renamed() {
            self.name.clone_from(&old.name);
            self.sorted_name.clone_from(&old.sorted_name);
        }
        self.exe = old
            .exe
            .clone()
            .filter(|exe| exe.to_string_lossy() != self.entry.exe);
        if old.options_changed() {
            self.launch_options.clone_from(&old.launch_options);
            self.split_options(presets);
        }
        self.restore_command &= old.restore_command;
        self.icon.clone_from(&old.icon);
        self.remove = old.remove;
    }

    fn edit(&self) -> Option<Edit> {
        self.changed().then(|| Edit {
            key: self.entry.key.clone(),
            app_id: self.entry.app_id,
            name: self.renamed().then(|| self.name.trim().to_owned()),
            exe: self.exe.clone(),
            launch_options: self.options_changed().then(|| self.launch_options.clone()),
            icon: self.icon.clone(),
            remove: self.remove,
        })
    }

    /// Returns the state text and colour, showing staged changes first.
    fn state_text(&self) -> (&'static str, Color32) {
        if self.remove {
            return ("Will be removed", YELLOW);
        }
        let changes = [
            self.exe.is_some(),
            self.renamed(),
            self.options_changed(),
            self.icon.is_some(),
        ];
        match changes {
            [true, false, false, false] if self.entry.state == State::Broken => {
                ("Relinked", YELLOW)
            }
            [true, false, false, false] => ("Executable changed", YELLOW),
            [false, true, false, false] => ("Renamed", YELLOW),
            [false, false, false, true] => ("Icon set", YELLOW),
            [false, false, false, false] => match self.entry.state {
                State::Broken => ("Broken", RED),
                State::Duplicate => ("Duplicate", ORANGE),
                State::Ok => ("OK", GREEN),
            },
            _ => ("Changed", YELLOW),
        }
    }

    /// Returns one line per staged change, for the save summary.
    fn describe(&self) -> Vec<String> {
        let name = &self.entry.name;
        if self.remove {
            let why = if self.entry.state == State::Duplicate {
                " (duplicate)"
            } else {
                ""
            };
            return vec![format!("Remove {name}{why}")];
        }
        let mut lines = Vec::new();
        if self.renamed() {
            lines.push(format!("Rename {name} → {}", self.name.trim()));
        }
        if let Some(exe) = &self.exe {
            lines.push(format!("Point {name} to {}", exe.display()));
        }
        if self.options_changed() {
            lines.push(format!(
                "Set launch options of {name}: {}",
                self.launch_options
            ));
        }
        if let Some(icon) = &self.icon {
            lines.push(format!("Set icon of {name} to {}", icon.display()));
        }
        lines
    }
}

mod touch;

pub struct Manager {
    /// The touch dialog that is open.
    touch_sheet: Option<touch::Sheet>,
    rows: Vec<Row>,
    /// The shortcuts.vdf bytes the rows were built from.
    loaded: Vec<u8>,
    search: String,
    /// Shown states: Broken, Duplicate, OK.
    shown: [bool; 3],
    only_changed: bool,
    grouped: bool,
    sort: Sort,
    ascending: bool,
    collapsed: Vec<State>,
    /// `Some(delete_art)` while the save summary is open.
    confirm: Option<bool>,
    /// The backups window's list, while it is open.
    pub backups: Option<Result<Vec<Backup>, String>>,
    /// The user's `grid/` folder.
    grid: PathBuf,
    /// `(done, total)` while missing art is being fetched.
    pub fetching: Option<(usize, usize)>,
    /// Key and app ID of the shortcut shown in the art panel.
    pub art_selected: Option<(String, u32)>,
    /// Shows cards instead of the list.
    grid_view: bool,
    presets: Vec<Preset>,
    /// Preset index and on/off while the apply window is open.
    apply_preset: Option<(usize, bool)>,
    /// The preset editor's rows and error, while it is open.
    presets_draft: Option<(Vec<Preset>, Option<String>)>,
    /// Shows only rows whose save sync needs attention.
    only_attention: bool,
    /// Sync IDs whose save sync needs attention.
    attention: HashSet<String>,
}

impl Manager {
    pub fn new() -> Self {
        Self {
            touch_sheet: None,
            rows: Vec::new(),
            loaded: Vec::new(),
            search: String::new(),
            shown: [true; 3],
            only_changed: false,
            grouped: true,
            sort: Sort::Name,
            ascending: true,
            collapsed: Vec::new(),
            confirm: None,
            backups: None,
            grid: PathBuf::new(),
            fetching: None,
            art_selected: None,
            grid_view: false,
            presets: launch::default_presets(),
            apply_preset: None,
            presets_draft: None,
            only_attention: false,
            attention: HashSet::new(),
        }
    }

    /// Replaces the preset list and finds the presets in every row again. Staged launch
    /// options are kept.
    pub fn set_presets(&mut self, presets: Vec<Preset>) {
        self.presets = presets;
        for row in &mut self.rows {
            row.split_options(&self.presets);
        }
    }

    /// Rebuilds the rows from `file`, whose bytes are `loaded`, with art from `grid`.
    /// Staged edits move to the shortcut with the same key and app ID, or else to the
    /// only shortcut with the same app ID. Returns the number of staged shortcuts that
    /// are gone from `file`; their edits are dropped.
    pub fn load(
        &mut self,
        file: &ShortcutsFile,
        loaded: Vec<u8>,
        games: &[FoundGame],
        grid: &Path,
    ) -> usize {
        let staged: Vec<Row> = std::mem::take(&mut self.rows)
            .into_iter()
            .filter(Row::changed)
            .collect();
        self.grid = grid.to_path_buf();
        self.rows = manage::inspect(file)
            .into_iter()
            .map(|entry| {
                let mut row = Row::new(entry);
                row.refresh_art(grid);
                row.split_options(&self.presets);
                row
            })
            .collect();
        let mut dropped = 0;
        for old in &staged {
            let same_id: Vec<usize> = (0..self.rows.len())
                .filter(|&i| self.rows[i].entry.app_id == old.entry.app_id)
                .collect();
            let target = same_id
                .iter()
                .copied()
                .find(|&i| self.rows[i].entry.key == old.entry.key)
                .or_else(|| (same_id.len() == 1).then(|| same_id[0]));
            match target {
                Some(i) => self.rows[i].take_staged(old, &self.presets),
                None => dropped += 1,
            }
        }
        self.loaded = loaded;
        self.confirm = None;
        self.update_candidates(games);
        dropped
    }

    /// Reverts every staged edit.
    pub fn discard(&mut self) {
        for row in &mut self.rows {
            row.revert(&self.presets);
        }
    }

    /// Records the result of fetching art for the shortcut `key`: refreshes its art
    /// state, stages the icon in `grid/` when the `icon` field does not name an existing
    /// file, and keeps the matched title as a name check.
    pub fn art_fetched(&mut self, key: &str, app_id: u32, result: Result<ArtReport, String>) {
        if let Some((done, _)) = &mut self.fetching {
            *done += 1;
        }
        let Some(row) = self
            .rows
            .iter_mut()
            .find(|r| r.entry.key == key && r.entry.app_id == app_id)
        else {
            return;
        };
        row.refresh_art(&self.grid);
        if row.icon.is_none() {
            row.icon.clone_from(&row.unused_icon);
        }
        match result {
            Ok(report) => {
                if let Some(check) = TitleCheck::from_art(&row.name, &report) {
                    row.title = Some((row.name.clone(), check));
                }
            }
            Err(err) => row.title = Some((row.name.clone(), TitleCheck::Failed(err))),
        }
    }

    /// Records art the art panel put into the slots of the shortcut `key`: refreshes its
    /// art state and stages its icon when the icon file changed.
    pub fn art_replaced(&mut self, key: &str, app_id: u32, report: Option<&ArtReport>) {
        let Some(row) = self
            .rows
            .iter_mut()
            .find(|r| r.entry.key == key && r.entry.app_id == app_id)
        else {
            return;
        };
        row.refresh_art(&self.grid);
        if let Some(icon) = report.and_then(ArtReport::icon) {
            row.icon = (icon.to_string_lossy() != row.entry.icon).then(|| icon.to_path_buf());
        }
    }

    /// Returns the current name and the executable of the shortcut `key`.
    pub fn row_info(&self, key: &str, app_id: u32) -> Option<(String, String)> {
        let row = self
            .rows
            .iter()
            .find(|r| r.entry.key == key && r.entry.app_id == app_id)?;
        let exe = row
            .exe
            .as_ref()
            .map_or_else(|| row.entry.exe.clone(), |e| e.display().to_string());
        Some((row.name.trim().to_owned(), exe))
    }

    /// Returns what the Saves panel needs about the shortcut `key`.
    pub fn shortcut_info(&self, key: &str, app_id: u32) -> Option<ShortcutInfo> {
        let row = self
            .rows
            .iter()
            .find(|r| r.entry.key == key && r.entry.app_id == app_id)?;
        let (exe, start_dir) = match &row.exe {
            Some(exe) => (
                exe.display().to_string(),
                exe.parent()
                    .map(|d| d.display().to_string())
                    .unwrap_or_default(),
            ),
            None => (row.entry.exe.clone(), row.entry.start_dir.clone()),
        };
        Some(ShortcutInfo {
            app_id,
            name: row.name.trim().to_owned(),
            exe,
            start_dir,
            wrapper: row.sync.clone(),
            launcher: row.launcher,
        })
    }

    /// Stages the save sync wrapper `"<program>" run <sync_id> --` for the shortcut `key`,
    /// or its removal when `sync_id` is `None`.
    pub fn set_sync(&mut self, key: &str, app_id: u32, program: &str, sync_id: Option<&str>) {
        let wrapper = sync_id.map(|id| SyncWrapper {
            program: program.to_owned(),
            sync_id: id.to_owned(),
        });
        if let Some(row) = self
            .rows
            .iter_mut()
            .find(|r| r.entry.key == key && r.entry.app_id == app_id)
        {
            row.set_sync(&self.presets, wrapper.as_ref());
        }
    }

    /// Stages `program` as the wrapper path of every synced shortcut that has another
    /// one, for example after the app moved. Returns the number of synced rows with a
    /// staged change, including rows whose wrapper is staged in this system's form.
    pub fn fix_wrappers(&mut self, program: &str) -> usize {
        let mut fixed = 0;
        for row in &mut self.rows {
            if row.sync.is_none() {
                continue;
            }
            if row.restore_command {
                fixed += 1;
            }
            if let Some(wrapper) = row.sync.clone()
                && wrapper.program != program
            {
                let new = SyncWrapper {
                    program: program.to_owned(),
                    sync_id: wrapper.sync_id,
                };
                row.set_sync(&self.presets, Some(&new));
                fixed += usize::from(!row.restore_command);
            }
        }
        fixed
    }

    /// Returns the sync IDs in the launch options of every shortcut.
    pub fn sync_ids(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter_map(|r| r.sync.as_ref().map(|w| w.sync_id.clone()))
            .collect()
    }

    /// Sets the sync IDs whose save sync needs attention.
    pub fn set_attention(&mut self, ids: HashSet<String>) {
        self.attention = ids;
    }

    /// Recomputes relink matches of broken rows from the scanned games.
    pub fn update_candidates(&mut self, games: &[FoundGame]) {
        for row in &mut self.rows {
            row.candidates = if row.entry.state == State::Broken {
                manage::relink_candidates(&row.entry.name, &row.entry.exe, games)
            } else {
                Vec::new()
            };
        }
    }

    pub fn loaded(&self) -> &[u8] {
        &self.loaded
    }

    pub fn pending(&self) -> usize {
        self.rows.iter().filter(|r| r.changed()).count()
    }

    pub fn broken(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| r.entry.state == State::Broken && r.exe.is_none() && !r.remove)
            .count()
    }

    pub fn edits(&self) -> Vec<Edit> {
        self.rows.iter().filter_map(Row::edit).collect()
    }

    /// Stages `exe` as the new executable of the shortcut `key`.
    pub fn set_exe(&mut self, key: &str, app_id: u32, exe: PathBuf) {
        if let Some(row) = self
            .rows
            .iter_mut()
            .find(|r| r.entry.key == key && r.entry.app_id == app_id)
        {
            row.exe = (exe.to_string_lossy() != row.entry.exe).then_some(exe);
        }
    }

    fn state_index(state: State) -> usize {
        match state {
            State::Broken => 0,
            State::Duplicate => 1,
            State::Ok => 2,
        }
    }

    /// Returns visible row indices, sorted, grouped by state when grouping is on.
    fn groups(&self) -> Vec<(Option<State>, Vec<usize>)> {
        let needle = self.search.trim().to_lowercase();
        let mut visible: Vec<usize> = (0..self.rows.len())
            .filter(|&i| {
                let row = &self.rows[i];
                self.shown[Self::state_index(row.entry.state)]
                    && (!self.only_changed || row.changed())
                    && (!self.only_attention
                        || row
                            .sync
                            .as_ref()
                            .is_some_and(|w| self.attention.contains(&w.sync_id)))
                    && (needle.is_empty() || row.sorted_name.to_lowercase().contains(&needle))
            })
            .collect();
        let name = |i: usize| self.rows[i].sorted_name.to_lowercase();
        visible.sort_by(|&a, &b| {
            let (ra, rb) = (&self.rows[a].entry, &self.rows[b].entry);
            let order = match self.sort {
                Sort::Name => name(a).cmp(&name(b)),
                Sort::LastPlayed => ra.last_played.cmp(&rb.last_played),
                Sort::State => ra.state.cmp(&rb.state).then(name(a).cmp(&name(b))),
            };
            if self.ascending {
                order
            } else {
                order.reverse()
            }
        });
        if !self.grouped {
            return vec![(None, visible)];
        }
        [State::Broken, State::Duplicate, State::Ok]
            .into_iter()
            .map(|state| {
                let rows = visible
                    .iter()
                    .copied()
                    .filter(|&i| self.rows[i].entry.state == state)
                    .collect();
                (Some(state), rows)
            })
            .filter(|(_, rows): &(Option<State>, Vec<usize>)| !rows.is_empty())
            .collect()
    }

    /// Shows the toolbar and the list or the cards. `editable` is false during an import;
    /// `source` is `None` without a SteamGridDB API key.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        editable: bool,
        source: Option<&Arc<SteamGridDb>>,
        thumbs: &mut Thumbs,
        worker: &Worker,
        sync: &SyncView,
    ) -> Option<Action> {
        let has_key = source.is_some();
        if crate::layout::touch(ui) {
            return self.touch_ui(ui, editable, source, thumbs, worker, sync);
        }
        let mut action = None;
        let pending = self.pending();
        let mut counts = [0usize; 3];
        for row in &self.rows {
            counts[Self::state_index(row.entry.state)] += 1;
        }
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Search names…")
                    .desired_width(200.0),
            );
            ui.separator();
            for (i, label) in ["Broken", "Duplicate", "OK"].into_iter().enumerate() {
                ui.toggle_value(&mut self.shown[i], format!("{label} {}", counts[i]));
            }
            ui.toggle_value(&mut self.only_changed, format!("Only changed {pending}"));
            let attention = self
                .rows
                .iter()
                .filter(|r| {
                    r.sync
                        .as_ref()
                        .is_some_and(|w| self.attention.contains(&w.sync_id))
                })
                .count();
            ui.toggle_value(
                &mut self.only_attention,
                format!("Sync: needs attention {attention}"),
            )
            .on_hover_text("Shortcuts with queued uploads, conflicts or failed checks");
            ui.separator();
            ui.checkbox(&mut self.grouped, "Group by state");
            ui.separator();
            cards::view_switch(ui, &mut self.grid_view);
            ui.separator();
            let duplicates = self
                .rows
                .iter()
                .filter(|r| r.entry.state == State::Duplicate && !r.remove)
                .count();
            if ui
                .add_enabled(
                    editable && duplicates > 0,
                    egui::Button::new("Remove duplicates"),
                )
                .on_hover_text("Remove every copy except the most recently played")
                .clicked()
            {
                for row in &mut self.rows {
                    if row.entry.state == State::Duplicate {
                        row.remove = true;
                    }
                }
            }
            if let Some((done, total)) = self.fetching {
                ui.spinner();
                ui.label(format!("Fetching art {done}/{total}"));
            } else {
                let wanted: Vec<(String, u32, String)> = self
                    .groups()
                    .into_iter()
                    .flat_map(|(_, rows)| rows)
                    .map(|i| &self.rows[i])
                    .filter(|r| (!r.art_missing.is_empty() || r.icon_unlinked()) && !r.remove)
                    .map(|r| {
                        (
                            r.entry.key.clone(),
                            r.entry.app_id,
                            r.name.trim().to_owned(),
                        )
                    })
                    .collect();
                let response = ui
                    .add_enabled(
                        editable && has_key && !wanted.is_empty(),
                        egui::Button::new(format!("Fetch missing art ({})", wanted.len())),
                    )
                    .on_hover_text(
                        "Download art for the empty slots of the shown shortcuts. Existing art is kept. Icons are linked on save.",
                    );
                let response = if has_key {
                    response
                } else {
                    response.on_disabled_hover_text("Set a SteamGridDB API key in Settings")
                };
                if response.clicked() {
                    self.fetching = Some((0, wanted.len()));
                    action = Some(Action::FetchArt(wanted));
                }
            }
            // A child Ui here takes a whole line when the row wraps; add the button directly.
            if editable {
                ui.menu_button("Presets", |ui| {
                    if ui.button("Apply a preset to shown shortcuts…").clicked() {
                        self.apply_preset = Some((0, true));
                    }
                    if ui.button("Edit presets…").clicked() {
                        self.presets_draft = Some((self.presets.clone(), None));
                    }
                });
            } else {
                ui.add_enabled(false, egui::Button::new("Presets"));
            }
            let synced: Vec<String> = self
                .groups()
                .into_iter()
                .flat_map(|(_, rows)| rows)
                .filter_map(|i| self.rows[i].sync.as_ref())
                .filter(|w| {
                    sync.local.contains_key(&w.sync_id) && !sync.playing.contains(&w.sync_id)
                })
                .map(|w| w.sync_id.clone())
                .collect();
            if ui
                .add_enabled(
                    !synced.is_empty() && sync.busy.is_empty(),
                    egui::Button::new(format!("Sync now ({})", synced.len())),
                )
                .on_hover_text(
                    "Sync the saves of the shown shortcuts. Conflicts and running games are skipped.",
                )
                .clicked()
            {
                action = Some(Action::SyncNow(synced));
            }
            if ui.button("Backups…").clicked() {
                action = Some(Action::OpenBackups);
            }
            if ui
                .button("Refresh")
                .on_hover_text("Reload from Steam; unsaved changes are kept")
                .clicked()
            {
                action = Some(Action::Refresh);
            }
        });
        ui.add_space(4.0);

        if self.rows.is_empty() {
            ui.centered_and_justified(|ui| ui.label("This Steam user has no non-Steam shortcuts."));
            return action;
        }

        let groups = self.groups();
        let mut toggle = None;
        if self.grid_view {
            if let Some(a) = self.cards_ui(ui, &groups, &mut toggle, source, thumbs, worker) {
                action = Some(a);
            }
        } else {
            egui::ScrollArea::horizontal()
                .auto_shrink(false)
                .show(ui, |ui| {
                    if let Some(a) = self.table_ui(ui, &groups, editable, &mut toggle, sync) {
                        action = Some(a);
                    }
                });
        }
        if let Some(state) = toggle {
            if let Some(pos) = self.collapsed.iter().position(|s| *s == state) {
                self.collapsed.remove(pos);
            } else {
                self.collapsed.push(state);
            }
        }
        action
    }

    /// Shows the shortcuts of `groups` as a table with resizable columns. Sets `toggle`
    /// when a group header is clicked. Returns the action a row asks for.
    fn table_ui(
        &mut self,
        ui: &mut egui::Ui,
        groups: &[(Option<State>, Vec<usize>)],
        editable: bool,
        toggle: &mut Option<State>,
        sync: &SyncView,
    ) -> Option<Action> {
        let mut action = None;
        let view = ui.clip_rect();
        let width = ui.available_width();
        let details = width >= DETAILS_MIN_WIDTH;
        let row_height = ui.spacing().interact_size.y + 4.0;
        let mut lines = Vec::new();
        for (state, indices) in groups {
            if let Some(state) = *state {
                lines.push(Line::Group(state, indices.len()));
                if self.collapsed.contains(&state) {
                    continue;
                }
            }
            lines.extend(indices.iter().map(|&i| Line::Row(i)));
        }
        let column_count = if details { 9 } else { 7 };
        // Name, Executable and Launch options share the width the other columns leave.
        let fixed = if details { 180.0 } else { 0.0 } + 44.0 + 90.0 + 120.0 + 30.0;
        let shared = width - fixed - ui.spacing().item_spacing.x * column_count as f32;
        let name_width = (shared * 0.25).clamp(120.0, 260.0);
        let options_width = (shared * 0.3).clamp(170.0, 300.0);
        let exe_width = (shared - name_width - options_width).clamp(160.0, 480.0);
        let mut columns = table::Columns::new(ui, ("shortcuts", details));
        let mut table = egui_extras::TableBuilder::new(ui)
            .id_salt(("shortcuts", details))
            .striped(true)
            .resizable(false)
            .auto_shrink(false)
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(columns.column(name_width, 80.0))
            .column(columns.column(exe_width, 80.0))
            .column(columns.column(options_width, 110.0));
        if details {
            table = table
                .column(columns.column(90.0, 50.0))
                .column(columns.column(90.0, 50.0));
        }
        table = table
            .column(columns.column(44.0, 36.0))
            .column(columns.column(90.0, 50.0))
            .column(columns.column(120.0, 50.0))
            .column(egui_extras::Column::remainder().at_least(30.0));
        table
            .header(row_height, |mut header| {
                columns.header_cell(&mut header, |ui| {
                    table::sort_header(ui, "Name", Sort::Name, &mut self.sort, &mut self.ascending);
                });
                columns.header_cell(&mut header, |ui| {
                    ui.strong("Executable");
                });
                columns.header_cell(&mut header, |ui| {
                    ui.strong("Launch options");
                });
                if details {
                    columns.header_cell(&mut header, |ui| {
                        ui.strong("App ID");
                    });
                    columns.header_cell(&mut header, |ui| {
                        table::sort_header(
                            ui,
                            "Last played",
                            Sort::LastPlayed,
                            &mut self.sort,
                            &mut self.ascending,
                        );
                    });
                }
                columns.header_cell(&mut header, |ui| {
                    ui.strong("Art");
                });
                columns.header_cell(&mut header, |ui| {
                    ui.strong("Saves");
                });
                columns.header_cell(&mut header, |ui| {
                    table::sort_header(
                        ui,
                        "State",
                        Sort::State,
                        &mut self.sort,
                        &mut self.ascending,
                    );
                });
                header.col(|_| {});
            })
            .body(|body| {
                body.rows(row_height, lines.len(), |mut table_row| {
                    match lines[table_row.index()] {
                        Line::Group(state, count) => {
                            let collapsed = self.collapsed.contains(&state);
                            table_row.col(|ui| {
                                let header = table::group_header(
                                    ui,
                                    view,
                                    collapsed,
                                    state_label(state),
                                    &count.to_string(),
                                );
                                if header.clicked() {
                                    *toggle = Some(state);
                                }
                            });
                            for _ in 1..column_count {
                                table_row.col(|_| {});
                            }
                        }
                        Line::Row(i) => {
                            let row = &mut self.rows[i];
                            let selected = self.art_selected.as_ref().is_some_and(|(k, id)| {
                                *k == row.entry.key && *id == row.entry.app_id
                            });
                            let save_state =
                                sync.state(row.sync.as_ref(), row.launcher, row.entry.app_id);
                            let cells = RowCells {
                                editable,
                                selected,
                                details,
                                save_state,
                            };
                            if let Some(a) = row_ui(&mut table_row, row, &self.presets, cells) {
                                action = Some(a);
                            }
                        }
                    }
                });
            });
        if lines.is_empty() {
            ui.add_space(12.0);
            ui.label(
                RichText::new("No shortcuts match the search and filters.").color(Color32::GRAY),
            );
        }
        action
    }

    /// Shows the shortcuts of `groups` as cards. Sets `toggle` when a group header is
    /// clicked. Returns [`Action::OpenArt`] when a card is clicked.
    fn cards_ui(
        &self,
        ui: &mut egui::Ui,
        groups: &[(Option<State>, Vec<usize>)],
        toggle: &mut Option<State>,
        source: Option<&Arc<SteamGridDb>>,
        thumbs: &mut Thumbs,
        worker: &Worker,
    ) -> Option<Action> {
        let mut action = None;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                for (state, indices) in groups {
                    if let Some(state) = *state {
                        let arrow = if self.collapsed.contains(&state) {
                            "⏵"
                        } else {
                            "⏷"
                        };
                        let label = format!("{arrow} {}  ({})", state_label(state), indices.len());
                        if ui
                            .add(egui::Button::new(RichText::new(label).strong()).frame(false))
                            .clicked()
                        {
                            *toggle = Some(state);
                        }
                        if self.collapsed.contains(&state) {
                            continue;
                        }
                    }
                    cards::rows(ui, indices, |ui, i| {
                        let row = &self.rows[i];
                        let picture = match &row.portrait {
                            Some(path) => Picture::File(path),
                            None => Picture::None,
                        };
                        let (status, color) = row.state_text();
                        let card = Card {
                            picture,
                            name: &row.name,
                            status: (status.to_owned(), color),
                            selected: self.art_selected.as_ref().is_some_and(|(k, id)| {
                                *k == row.entry.key && *id == row.entry.app_id
                            }),
                            dimmed: row.remove,
                        };
                        let output = cards::card(ui, &card, None, thumbs, source, worker);
                        let key = row.entry.key.clone();
                        let app_id = row.entry.app_id;
                        if output.clicked && crate::layout::touch(ui) {
                            action = Some(Action::OpenGame { key, app_id });
                        } else if output.clicked && !row.remove {
                            action = Some(Action::OpenArt { key, app_id });
                        }
                    });
                }
                if groups.iter().all(|(_, rows)| rows.is_empty()) {
                    ui.label(
                        RichText::new("No shortcuts match the search and filters.")
                            .color(Color32::GRAY),
                    );
                }
            });
        action
    }

    /// Shows the footer. `save_block` is the reason saving is not possible, if any. With
    /// `can_close_steam`, the only reason is that Steam is running and the save summary
    /// offers to close it.
    pub fn footer(&mut self, ui: &mut egui::Ui, save_block: Option<&str>, can_close_steam: bool) {
        if crate::layout::touch(ui) {
            self.touch_footer(ui, save_block, can_close_steam);
            return;
        }
        let pending = self.pending();
        let duplicates = self
            .rows
            .iter()
            .filter(|r| r.entry.state == State::Duplicate)
            .count();
        let label = RichText::new(format!("Save {}", table::count(pending, "change"))).strong();
        let response = ui.add_enabled(
            pending > 0 && (save_block.is_none() || can_close_steam),
            egui::Button::new(label),
        );
        let response = match save_block {
            Some(reason) if pending > 0 => response.on_disabled_hover_text(reason),
            _ => response,
        };
        if response.clicked() {
            self.confirm = Some(false);
        }
        if ui
            .add_enabled(pending > 0, egui::Button::new("Discard"))
            .clicked()
        {
            self.discard();
        }
        ui.label(format!(
            "{} · {} broken · {}",
            table::count(self.rows.len(), "shortcut"),
            self.broken(),
            table::count(duplicates, "duplicate")
        ));
        if pending > 0 {
            ui.label(
                RichText::new("Importing is paused while there are unsaved changes")
                    .color(Color32::GRAY),
            );
        }
    }

    /// Shows the save summary and the backups window. `save_block` and `can_close_steam`
    /// are as in [`Self::footer`].
    pub fn windows(
        &mut self,
        ctx: &egui::Context,
        save_block: Option<&str>,
        can_close_steam: bool,
    ) -> Option<Action> {
        let mut action = None;
        if let Some(mut delete_art) = self.confirm {
            let mut close = false;
            let removes = self.rows.iter().any(|r| r.remove);
            egui::Modal::new(egui::Id::unique("save-summary")).show(ctx, |ui| {
                ui.set_max_width(600.0);
                ui.heading(format!(
                    "Save {} to Steam?",
                    table::count(self.pending(), "change")
                ));
                egui::ScrollArea::vertical()
                    .max_height(300.0)
                    .show(ui, |ui| {
                        for line in self.rows.iter().flat_map(Row::describe) {
                            ui.label(format!("• {line}"));
                        }
                    });
                if removes {
                    ui.checkbox(&mut delete_art, "Also delete the art of removed shortcuts");
                }
                ui.small(
                    "Art, playtime and Proton prefixes stay attached. A backup is made first.",
                );
                ui.horizontal(|ui| {
                    if can_close_steam {
                        if ui.button("Close Steam and save").clicked() {
                            action = Some(Action::CloseSteamAndSave { delete_art });
                            close = true;
                        }
                    } else if ui
                        .add_enabled(save_block.is_none(), egui::Button::new("Save"))
                        .clicked()
                    {
                        action = Some(Action::Save { delete_art });
                        close = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                    if let Some(reason) = save_block {
                        ui.label(RichText::new(reason).color(ORANGE));
                    }
                });
            });
            self.confirm = if close { None } else { Some(delete_art) };
        }

        if let Some(list) = &self.backups {
            let mut open = true;
            let pending = self.pending();
            egui::Window::new("Backups of shortcuts.vdf")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| match list {
                    Err(err) => {
                        ui.colored_label(RED, err);
                    }
                    Ok(list) if list.is_empty() => {
                        ui.label("No backups yet.");
                    }
                    Ok(list) => {
                        egui::Grid::new("backups").striped(true).show(ui, |ui| {
                            for backup in list {
                                ui.label(&backup.label);
                                ui.label(
                                    RichText::new(match backup.shortcuts {
                                        Some(n) => table::count(n, "shortcut"),
                                        None => "unreadable".into(),
                                    })
                                    .color(Color32::GRAY),
                                );
                                let block = save_block
                                    .or((pending > 0)
                                        .then_some("Save or discard the changes first"));
                                let response = ui.add_enabled(
                                    block.is_none() && backup.shortcuts.is_some(),
                                    egui::Button::new("Restore").small(),
                                );
                                let response = match block {
                                    Some(reason) => response.on_disabled_hover_text(reason),
                                    None => response,
                                };
                                if response.clicked() {
                                    action = Some(Action::Restore(backup.path.clone()));
                                }
                                ui.end_row();
                            }
                        });
                        ui.small(
                            "A restore backs up the current file first. The newest 10 backups are kept.",
                        );
                    }
                });
            if !open {
                self.backups = None;
            }
        }
        self.apply_preset_window(ctx);
        if let Some(a) = self.presets_window(ctx) {
            action = Some(a);
        }
        action
    }

    /// Shows the window that turns one preset on or off for every shown shortcut. The
    /// changes are staged.
    fn apply_preset_window(&mut self, ctx: &egui::Context) {
        let Some((mut index, mut on)) = self.apply_preset else {
            return;
        };
        let shown: Vec<usize> = self
            .groups()
            .into_iter()
            .flat_map(|(_, rows)| rows)
            .filter(|&i| !self.rows[i].remove)
            .collect();
        let (mut apply, mut close) = (false, false);
        egui::Modal::new(egui::Id::unique("apply-preset")).show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.heading("Apply a preset to the shown shortcuts");
            if let Some(preset) = self.presets.get(index) {
                egui::ComboBox::from_label("Preset")
                    .selected_text(&preset.name)
                    .show_ui(ui, |ui| {
                        for (i, preset) in self.presets.iter().enumerate() {
                            ui.selectable_value(&mut index, i, &preset.name);
                        }
                    });
                ui.horizontal(|ui| {
                    ui.radio_value(&mut on, true, "Turn on");
                    ui.radio_value(&mut on, false, "Turn off");
                });
                if on && let Some(reason) = self.presets[index].unavailable_reason() {
                    ui.colored_label(ORANGE, reason);
                }
                let changes = shown
                    .iter()
                    .filter(|&&i| self.rows[i].options_presets.contains(&index) != on)
                    .count();
                ui.label(format!(
                    "Changes {changes} of the {} shown shortcuts. Save writes them to Steam.",
                    shown.len()
                ));
            } else {
                ui.label("There are no presets. Add one with Presets → Edit presets…");
            }
            ui.horizontal(|ui| {
                apply = ui
                    .add_enabled(
                        self.presets
                            .get(index)
                            .is_some_and(|p| !on || p.unavailable_reason().is_none()),
                        egui::Button::new("Apply"),
                    )
                    .clicked();
                close = ui.button("Cancel").clicked();
            });
        });
        if apply {
            for i in shown {
                self.rows[i].set_preset(&self.presets, index, on);
            }
        }
        self.apply_preset = (!apply && !close).then_some((index, on));
    }

    /// Shows the preset editor. Returns [`Action::SavePresets`] when the user saves a
    /// valid list.
    fn presets_window(&mut self, ctx: &egui::Context) -> Option<Action> {
        let (mut draft, mut error) = self.presets_draft.take()?;
        let mut open = true;
        let (mut save, mut cancel) = (false, false);
        egui::Window::new("Launch option presets")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(
                        "Game arguments: -w 3440 -h 1440 or /WineDetectionEnabled:False\nWrapper programs: gamemoderun or mangohud\nEnvironment settings: NAME=value",
                    )
                    .small()
                    .color(Color32::GRAY),
                );
                let mut remove = None;
                egui::Grid::new("presets")
                    .num_columns(4)
                    .spacing([8.0, 6.0])
                    .show(ui, |ui| {
                        ui.strong("Name");
                        ui.strong("Text");
                        ui.strong("Type");
                        ui.end_row();
                        for (i, preset) in draft.iter_mut().enumerate() {
                            // A grid cell limits `desired_width` to the column's previous width; a
                            // fixed size lets the column grow.
                            let height = ui.spacing().interact_size.y;
                            ui.add_sized(
                                [110.0, height],
                                egui::TextEdit::singleline(&mut preset.name),
                            );
                            ui.add_sized(
                                [250.0, height],
                                egui::TextEdit::singleline(&mut preset.text).hint_text(
                                    match preset.kind {
                                        PresetKind::Arguments => "-w 3440 -h 1440",
                                        PresetKind::Wrapper => "gamemoderun",
                                        PresetKind::Environment => "NAME=value",
                                    },
                                ),
                            );
                            egui::ComboBox::from_id_salt(("preset-kind", i))
                                .selected_text(preset_kind_label(preset.kind))
                                .show_ui(ui, |ui| {
                                    for kind in [
                                        PresetKind::Arguments,
                                        PresetKind::Wrapper,
                                        PresetKind::Environment,
                                    ] {
                                        ui.selectable_value(
                                            &mut preset.kind,
                                            kind,
                                            preset_kind_label(kind),
                                        );
                                    }
                                });
                            if ui.small_button("Remove").clicked() {
                                remove = Some(i);
                            }
                            ui.end_row();
                        }
                    });
                if let Some(i) = remove {
                    draft.remove(i);
                }
                if ui.button("Add preset").clicked() {
                    draft.push(Preset {
                        name: String::new(),
                        text: String::new(),
                        kind: PresetKind::Arguments,
                    });
                }
                if let Some(error) = &error {
                    ui.colored_label(RED, error);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    save = ui.button("Save").clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if save {
            match clean_presets(&draft) {
                Ok(presets) => return Some(Action::SavePresets(presets)),
                Err(message) => error = Some(message),
            }
        }
        if open && !cancel {
            self.presets_draft = Some((draft, error));
        }
        None
    }
}

fn preset_kind_label(kind: PresetKind) -> &'static str {
    match kind {
        PresetKind::Arguments => "Game arguments",
        PresetKind::Wrapper => "Wrapper program",
        PresetKind::Environment => "Environment settings",
    }
}

/// Returns `draft` with names and texts trimmed and empty rows dropped, or the reason it
/// cannot be saved.
fn clean_presets(draft: &[Preset]) -> Result<Vec<Preset>, String> {
    let mut presets: Vec<Preset> = Vec::new();
    for preset in draft {
        let (name, text) = (preset.name.trim(), preset.text.trim());
        if name.is_empty() && text.is_empty() {
            continue;
        }
        if name.is_empty() || text.is_empty() {
            return Err("Every preset needs a name and a text.".into());
        }
        if let Err(message) = preset.validate() {
            return Err(format!("\"{name}\": {message}"));
        }
        if presets.iter().any(|p| p.name == name) {
            return Err(format!("Two presets are named \"{name}\"."));
        }
        presets.push(Preset {
            name: name.to_owned(),
            text: text.to_owned(),
            kind: preset.kind,
        });
    }
    Ok(presets)
}

/// What a shortcut row shows.
struct RowCells {
    /// False during an import.
    editable: bool,
    /// The row is shown in the art panel.
    selected: bool,
    /// Adds the App ID and Last played cells.
    details: bool,
    save_state: SaveState,
}

/// Shows the cells of one shortcut row and returns the action it asks for.
fn row_ui(
    table_row: &mut egui_extras::TableRow<'_, '_>,
    row: &mut Row,
    presets: &[Preset],
    cells: RowCells,
) -> Option<Action> {
    let RowCells {
        editable,
        selected,
        details,
        save_state,
    } = cells;
    let mut action = None;
    let removed = row.remove;
    let strike = |text: RichText| {
        if removed { text.strikethrough() } else { text }
    };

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
        ui.add_enabled_ui(editable && !row.remove, |ui| {
            let field = egui::TextEdit::singleline(&mut row.name).id(egui::Id::unique((
                "shortcut-name",
                &row.entry.key,
                row.entry.app_id,
            )));
            if ui.add_sized(size, field).lost_focus() {
                row.sorted_name.clone_from(&row.name);
            }
        });
        if let Some((checked, check)) = &row.title
            && *checked == row.name
            && let Some(title) = title_check_ui(ui, check, editable && !row.remove)
        {
            row.title = Some((title.clone(), TitleCheck::Same));
            row.sorted_name.clone_from(&title);
            row.name = title;
        }
    });

    table_row.col(|ui| {
        let (path, color) = match &row.exe {
            Some(exe) => (exe.display().to_string(), YELLOW),
            None if row.entry.state == State::Broken => (row.entry.exe.clone(), RED),
            None => (row.entry.exe.clone(), ui.visuals().text_color()),
        };
        let relink = row.entry.state == State::Broken && row.exe.is_none() && !row.remove;
        let label_width = ui.available_width() - if relink { 96.0 } else { 0.0 };
        let label = egui::Label::new(strike(RichText::new(&path).color(color)))
            .truncate()
            .show_tooltip_when_elided(false)
            .sense(egui::Sense::click());
        let response = ui
            .allocate_ui_with_layout(
                egui::vec2(label_width.max(20.0), ui.spacing().interact_size.y),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| ui.add(label),
            )
            .inner
            .on_hover_text(format!("{path}\nDouble-click to choose another executable"));
        if editable && !row.remove && response.double_clicked() {
            action = Some(Action::BrowseExe {
                key: row.entry.key.clone(),
                app_id: row.entry.app_id,
                dir: browse_dir(row),
            });
        }
        if relink {
            ui.add_enabled_ui(editable, |ui| {
                egui::ComboBox::from_id_salt(("relink", &row.entry.key))
                    .selected_text("Relink")
                    .width(80.0)
                    .show_ui(ui, |ui| {
                        ui.set_min_width(480.0);
                        if row.candidates.is_empty() {
                            ui.label(
                                RichText::new("No match in the scan folders").color(Color32::GRAY),
                            );
                        }
                        let mut picked = None;
                        for candidate in &row.candidates {
                            let why = match candidate.reason {
                                MatchReason::SameFileName => "same file name",
                                MatchReason::SimilarName => "similar name",
                            };
                            if ui
                                .selectable_label(
                                    false,
                                    format!("{}   ({why})", candidate.exe.display()),
                                )
                                .clicked()
                            {
                                picked = Some(candidate.exe.clone());
                            }
                        }
                        ui.separator();
                        if ui.selectable_label(false, "Browse…").clicked() {
                            action = Some(Action::BrowseExe {
                                key: row.entry.key.clone(),
                                app_id: row.entry.app_id,
                                dir: browse_dir(row),
                            });
                        }
                        if picked.is_some() {
                            row.exe = picked;
                        }
                    });
            });
        }
    });

    table_row.col(|ui| {
        let size = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
        options_ui(ui, row, presets, editable && !row.remove, size);
    });

    if details {
        table_row.col(|ui| {
            ui.label(strike(
                RichText::new(row.entry.app_id.to_string()).color(Color32::GRAY),
            ));
        });
        table_row.col(|ui| {
            ui.label(strike(
                RichText::new(last_played(row.entry.last_played)).color(Color32::GRAY),
            ));
        });
    }
    let unlinked = row.icon_unlinked();
    let have = ArtKind::ALL.len() - row.art_missing.len() - usize::from(unlinked);
    let color = if have == ArtKind::ALL.len() {
        GREEN
    } else {
        ORANGE
    };
    let mut hover = "Choose art".to_owned();
    if unlinked {
        hover = format!("Icon not linked; Fetch missing art links it on save.\n{hover}");
    }
    if !row.art_missing.is_empty() {
        let missing: Vec<&str> = row.art_missing.iter().map(|k| k.label()).collect();
        hover = format!("Missing: {}\n{hover}", missing.join(", "));
    }
    let art_text = RichText::new(format!("{have}/{}", ArtKind::ALL.len())).color(color);
    table_row.col(|ui| {
        if ui
            .add_enabled(
                !row.remove,
                egui::Button::new(art_text).small().selected(selected),
            )
            .on_hover_text(hover)
            .clicked()
        {
            action = Some(Action::OpenArt {
                key: row.entry.key.clone(),
                app_id: row.entry.app_id,
            });
        }
    });
    table_row.col(|ui| {
        let (label, color) = save_state.label();
        if ui
            .add_enabled(
                !row.remove,
                egui::Button::new(RichText::new(label).color(color)).small(),
            )
            .on_hover_text(crate::sync_ui::brief_text(&save_state.hover()))
            .clicked()
        {
            action = Some(Action::OpenSaves {
                key: row.entry.key.clone(),
                app_id: row.entry.app_id,
            });
        }
    });
    table_row.col(|ui| {
        let (state, color) = row.state_text();
        ui.add(egui::Label::new(RichText::new(state).color(color)).truncate());
    });
    table_row.col(|ui| {
        if row.changed() {
            if ui
                .add_enabled(editable, egui::Button::new("↺").small())
                .on_hover_text("Undo the changes to this shortcut")
                .clicked()
            {
                row.revert(presets);
            }
        } else if table::cross_button(ui, editable)
            .on_hover_text("Remove this shortcut")
            .clicked()
        {
            row.remove = true;
        }
    });
    action
}

/// Returns the nearest existing folder above the staged or stored executable of `row`.
fn browse_dir(row: &Row) -> Option<PathBuf> {
    let exe = row
        .exe
        .clone()
        .unwrap_or_else(|| PathBuf::from(&row.entry.exe));
    exe.ancestors()
        .skip(1)
        .find(|dir| dir.is_dir())
        .map(Path::to_path_buf)
}

/// Shows the launch options of `row` as one field of `size`: a chip per preset found,
/// the remaining text, and a ⏷ menu with the preset checkboxes. Chips that do not fit
/// fold into a `+N` chip.
fn options_ui(
    ui: &mut egui::Ui,
    row: &mut Row,
    presets: &[Preset],
    enabled: bool,
    size: egui::Vec2,
) {
    let stroke = if row.options_changed() {
        egui::Stroke::new(1.0, YELLOW)
    } else {
        ui.visuals().widgets.inactive.bg_stroke
    };
    let margin = 3.0;
    egui::Frame::new()
        .fill(ui.visuals().extreme_bg_color)
        .stroke(stroke)
        .corner_radius(2.0)
        .inner_margin(egui::Margin::symmetric(margin as i8, 0))
        .show(ui, |ui| {
            // The frame adds its margin and stroke outside this size; the cell clips
            // anything wider.
            ui.set_width(size.x - 2.0 * (margin + stroke.width));
            ui.set_height(size.y);
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                let font = egui::TextStyle::Small.resolve(ui.style());
                let arrow = ui
                    .painter()
                    .layout_no_wrap(
                        "⏷".to_owned(),
                        egui::TextStyle::Button.resolve(ui.style()),
                        Color32::WHITE,
                    )
                    .size()
                    .x;
                let button_width = (arrow + 2.0 * ui.spacing().button_padding.x).max(size.y);
                let menu_width = button_width + ui.spacing().item_spacing.x;
                let names: Vec<&str> = row
                    .options_presets
                    .iter()
                    .filter_map(|&i| presets.get(i))
                    .map(|p| p.name.as_str())
                    .collect();
                if let Some(wrapper) = &row.sync {
                    chip(ui, "☁", &font).on_hover_text(format!(
                        "Save sync: cloud game {}\n{} {} {} --",
                        wrapper.sync_id,
                        wrapper.program,
                        launch::RUN,
                        wrapper.sync_id
                    ));
                }
                let mut budget = ui.available_width() - menu_width - OPTIONS_TEXT_MIN_WIDTH;
                let mut shown = 0;
                for name in &names {
                    let width = chip_width(ui, name, &font);
                    let more = names.len() - shown - 1;
                    let reserve = if more > 0 {
                        chip_width(ui, &format!("+{more}"), &font)
                    } else {
                        0.0
                    };
                    if width + reserve > budget {
                        break;
                    }
                    budget -= width;
                    shown += 1;
                }
                for (name, &i) in names.iter().zip(&row.options_presets).take(shown) {
                    chip(ui, name, &font).on_hover_text(&presets[i].text);
                }
                if shown < names.len() {
                    chip(ui, &format!("+{}", names.len() - shown), &font)
                        .on_hover_text(names[shown..].join(", "));
                }
                let field = egui::TextEdit::singleline(&mut row.options_text)
                    .frame(egui::Frame::NONE)
                    .margin(egui::Margin::symmetric(0, 2))
                    .desired_width(ui.available_width() - menu_width)
                    .id(egui::Id::unique((
                        "shortcut-options",
                        &row.entry.key,
                        row.entry.app_id,
                    )));
                let response = ui.add_enabled(enabled, field).on_hover_text(
                    if row.launch_options.is_empty() {
                        "No launch options"
                    } else {
                        &row.launch_options
                    },
                );
                if response.changed() {
                    row.launch_options = row.wrap(launch::join(
                        &row.options_presets,
                        &row.options_text,
                        presets,
                    ));
                }
                if response.lost_focus() {
                    row.split_options(presets);
                }
                ui.add_enabled_ui(enabled, |ui| {
                    let config = egui::containers::menu::MenuConfig::new()
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
                    let button = egui::Button::new("⏷").min_size(egui::vec2(button_width, size.y));
                    egui::containers::menu::MenuButton::from_button(button)
                        .config(config)
                        .ui(ui, |ui| options_menu(ui, row, presets));
                });
            });
        });
}

/// Shows the preset checkboxes of `row` and its full launch options.
fn options_menu(ui: &mut egui::Ui, row: &mut Row, presets: &[Preset]) {
    ui.set_max_width(420.0);
    if presets.is_empty() {
        ui.label(RichText::new("No presets").color(Color32::GRAY));
    }
    for (i, preset) in presets.iter().enumerate() {
        let mut on = row.options_presets.contains(&i);
        let reason = preset.unavailable_reason();
        if ui
            .add_enabled(
                on || reason.is_none(),
                egui::Checkbox::new(&mut on, &preset.name),
            )
            .on_hover_text(reason.unwrap_or(&preset.text))
            .on_disabled_hover_text(reason.unwrap_or(&preset.text))
            .changed()
        {
            row.set_preset(presets, i, on);
        }
    }
    if let Some(fixed) =
        launch::repair_preset_placement(&launch::remove_sync(&row.launch_options), presets)
    {
        ui.colored_label(ORANGE, "Argument placement needs updating.");
        if ui.button("Fix argument placement").clicked() {
            row.launch_options = row.wrap(fixed);
            row.split_options(presets);
        }
    }
    ui.separator();
    ui.label(
        RichText::new("Saved to Steam as")
            .small()
            .color(Color32::GRAY),
    );
    let full = if row.launch_options.is_empty() {
        "(none)"
    } else {
        &row.launch_options
    };
    // Menus lay out justified, which stretches the spaces of wrapped lines.
    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.add(egui::Label::new(RichText::new(full).monospace()).wrap());
    });
    if presets.is_empty() {
        ui.label(
            RichText::new("Add presets in Presets → Edit presets…")
                .small()
                .color(Color32::GRAY),
        );
    }
}

fn chip_width(ui: &egui::Ui, text: &str, font: &egui::FontId) -> f32 {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font.clone(), CHIP_TEXT);
    galley.size().x + 12.0 + ui.spacing().item_spacing.x
}

/// Draws a rounded label for a preset name.
fn chip(ui: &mut egui::Ui, text: &str, font: &egui::FontId) -> egui::Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font.clone(), CHIP_TEXT);
    let size = egui::vec2(galley.size().x + 12.0, galley.size().y + 2.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect_filled(rect, size.y / 2.0, CHIP_FILL);
    let pos = rect.center() - galley.size() / 2.0;
    ui.painter().galley(pos, galley, CHIP_TEXT);
    response
}

fn state_label(state: State) -> &'static str {
    match state {
        State::Broken => "Broken · executable not found",
        State::Duplicate => "Duplicate · same executable and arguments as another shortcut",
        State::Ok => "OK",
    }
}

/// Formats a Unix time as a local date, or "never" for 0.
fn last_played(seconds: u32) -> String {
    if seconds == 0 {
        return "never".into();
    }
    jiff::Timestamp::from_second(i64::from(seconds))
        .map(|t| {
            t.to_zoned(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d")
                .to_string()
        })
        .unwrap_or_else(|_| "?".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use steamshelve_core::shortcuts::NewShortcut;

    fn file(names: &[&str]) -> ShortcutsFile {
        let mut file = ShortcutsFile::default();
        for name in names {
            file.add(&NewShortcut {
                name: (*name).into(),
                exe: format!("/games/{name}/{name}").into(),
                start_dir: format!("/games/{name}").into(),
                icon: None,
            });
        }
        file
    }

    #[test]
    fn preset_editor_keeps_types_and_rejects_wrapper_flags() {
        let mut preset = Preset::new("Resolution", "-w 3440 -h 1440");
        assert_eq!(
            clean_presets(&[preset.clone()]).unwrap()[0].kind,
            PresetKind::Arguments
        );
        preset.kind = PresetKind::Wrapper;
        assert!(clean_presets(&[preset.clone()]).is_err());
        preset.text = "gamemoderun".into();
        assert_eq!(
            clean_presets(&[preset]).unwrap()[0].kind,
            PresetKind::Wrapper
        );
    }

    #[test]
    fn load_keeps_staged_edits_by_app_id() {
        let mut manager = Manager::new();
        manager.load(&file(&["A", "B", "C"]), Vec::new(), &[], Path::new(""));
        manager.rows[1].remove = true;
        manager.rows[2].name = "C renamed".into();

        // Steam removed A, so B and C have new keys.
        let dropped = manager.load(&file(&["B", "C"]), Vec::new(), &[], Path::new(""));

        assert_eq!(dropped, 0);
        let edits = manager.edits();
        assert_eq!(edits.len(), 2);
        assert!(edits[0].remove && edits[0].key == "0");
        assert_eq!(edits[1].name.as_deref(), Some("C renamed"));
        assert_eq!(edits[1].key, "1");
    }

    #[test]
    fn load_drops_edits_of_shortcuts_that_are_gone() {
        let mut manager = Manager::new();
        manager.load(&file(&["A", "B"]), Vec::new(), &[], Path::new(""));
        manager.rows[0].remove = true;

        let dropped = manager.load(&file(&["B"]), Vec::new(), &[], Path::new(""));

        assert_eq!(dropped, 1);
        assert!(manager.edits().is_empty());
    }
}
