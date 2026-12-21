//! The Save sync steps of the Settings window. The step states come from
//! `steamshelve_core::setup::steps`.

use std::path::{Path, PathBuf};

use eframe::egui::{self, Color32, RichText};
use steamshelve_core::cloud::{self, RemoteInfo, StoreKind};
use steamshelve_core::config::{StatusWindow, SyncSettings};
use steamshelve_core::setup::{self, Findings, Problem, Remote, State, Step, Test};
use steamshelve_core::sync;

use crate::sync_ui::{GREEN, ORANGE, RED};

/// The store, rclone, remote and folders a test result belongs to.
pub type TestKey = [String; 5];

/// The Save sync fields of the Settings window and what was found for them.
pub struct SyncDraft {
    pub device: String,
    pub store: Option<StoreKind>,
    pub rclone: String,
    pub remote: String,
    pub folder: String,
    pub cloud_folder: String,
    pub keep: String,
    pub status_window: bool,
    new_account: bool,
    service: usize,
    new_name: String,
    client_id: String,
    client_secret: String,
    /// The `rclone` field this was found for, and the program with its version.
    rclone_found: Option<(String, setup::Found)>,
    remotes: Option<Result<Vec<Remote>, String>>,
    /// The remote name looked up and its type and client ID.
    remote_info: Option<(String, Option<RemoteInfo>)>,
    test: Option<(TestKey, Test)>,
    /// Whether to test the saved setup once its earlier steps pass.
    auto_test: bool,
    /// The step opened with Change.
    opened: Option<Step>,
    confirm_install: bool,
    installing: bool,
    install_error: Option<String>,
    signing_in: bool,
    /// The client ID fields of an existing Drive account are shown.
    change_client: bool,
    account_error: Option<String>,
    /// A [`DraftAction::LookUp`] runs.
    looking_up: bool,
}

/// Work the Save sync steps ask the app for.
pub enum DraftAction {
    BrowseRclone,
    BrowseFolder,
    InstallRclone,
    /// Create remote `name` of `kind` with rclone options (key, value).
    CreateRemote {
        rclone: PathBuf,
        name: String,
        kind: String,
        options: Vec<(String, String)>,
    },
    /// Sign in with a Google client ID and secret, then store them on Drive remote `name`.
    SetDriveClient {
        rclone: PathBuf,
        name: String,
        client_id: String,
        client_secret: String,
    },
    /// Sign in to remote `name` again, keeping its client ID.
    Reconnect {
        rclone: PathBuf,
        name: String,
    },
    /// Find rclone for the `rclone` field `setting`, its remotes and remote `remote`.
    LookUp {
        setting: String,
        remote: String,
    },
    /// Test the store of `settings`; the result belongs to `key`.
    Test {
        settings: SyncSettings,
        key: TestKey,
    },
}

impl SyncDraft {
    pub fn working(&self) -> bool {
        self.installing
            || self.signing_in
            || self.looking_up
            || self
                .test
                .as_ref()
                .is_some_and(|(_, t)| matches!(t, Test::Running))
    }

    pub fn new(settings: &SyncSettings) -> Self {
        let path = |p: &Option<PathBuf>| {
            p.as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        };
        Self {
            device: settings.device.clone().unwrap_or_default(),
            store: settings.store,
            rclone: path(&settings.rclone),
            remote: settings.remote.clone().unwrap_or_default(),
            folder: path(&settings.folder),
            cloud_folder: settings.cloud_folder.clone().unwrap_or_default(),
            keep: settings.keep.map(|k| k.to_string()).unwrap_or_default(),
            status_window: settings.status_window() == StatusWindow::Always,
            new_account: false,
            service: 0,
            new_name: "steamshelve".to_owned(),
            client_id: String::new(),
            client_secret: String::new(),
            change_client: false,
            rclone_found: None,
            remotes: None,
            remote_info: None,
            test: None,
            auto_test: settings.store.is_some(),
            opened: None,
            confirm_install: false,
            installing: false,
            install_error: None,
            signing_in: false,
            account_error: None,
            looking_up: false,
        }
    }

    /// Returns the settings the fields describe, or what is wrong with them.
    pub fn settings(&self) -> Result<SyncSettings, String> {
        let settings = self.transfer_settings()?;
        if settings.store.is_some() {
            cloud::open(&settings).map_err(|e| e.to_string())?;
        }
        Ok(settings)
    }

    /// Returns the fields without requiring a complete account or folder setup.
    pub fn transfer_settings(&self) -> Result<SyncSettings, String> {
        let text = |s: &str| {
            let s = s.trim();
            (!s.is_empty()).then(|| s.to_owned())
        };
        let keep = match self.keep.trim() {
            "" => None,
            n => Some(
                n.parse::<usize>()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or("Backups to keep must be a whole number above 0.")?,
            ),
        };
        let settings = SyncSettings {
            device: text(&self.device),
            store: self.store,
            rclone: text(&self.rclone).map(PathBuf::from),
            remote: text(&self.remote),
            folder: text(&self.folder).map(PathBuf::from),
            cloud_folder: text(&self.cloud_folder),
            keep,
            status_window: Some(if self.status_window {
                StatusWindow::Always
            } else {
                StatusWindow::Problems
            }),
        };
        Ok(settings)
    }

    pub fn picked_rclone(&mut self, path: PathBuf) {
        self.rclone = path.display().to_string();
        self.remotes = None;
        self.remote_info = None;
    }

    pub fn installed(&mut self, result: Result<PathBuf, String>) {
        self.installing = false;
        match result {
            Ok(path) => {
                self.install_error = None;
                self.picked_rclone(path);
            }
            Err(err) => self.install_error = Some(err),
        }
    }

    /// Records the result of a browser sign-in for remote `name`.
    pub fn signed_in(&mut self, result: Result<String, String>) {
        self.signing_in = false;
        match result {
            Ok(name) => {
                self.account_error = None;
                self.remote = name;
                self.new_account = false;
                self.remotes = None;
                self.remote_info = None;
                self.client_id.clear();
                self.client_secret.clear();
                self.change_client = false;
                self.test = None;
                self.auto_test = true;
                self.opened = None;
            }
            Err(err) => self.account_error = Some(err),
        }
    }

    /// Records a test result. Results for changed fields are dropped.
    pub fn tested(&mut self, key: TestKey, result: Result<(), Problem>) {
        if self.test.as_ref().is_some_and(|(k, _)| *k == key) {
            let test = match result {
                Ok(()) => Test::Passed,
                Err(problem) => Test::Failed(problem),
            };
            self.test = Some((key, test));
        }
    }

    fn test_key(&self) -> TestKey {
        [
            self.store
                .map(|s| s.as_str())
                .unwrap_or_default()
                .to_owned(),
            self.rclone.trim().to_owned(),
            self.remote.trim().to_owned(),
            self.folder.trim().to_owned(),
            self.cloud_folder.trim().to_owned(),
        ]
    }

    /// Returns a lookup of rclone and its remotes when the fields changed since the last
    /// one, unless one runs.
    fn refresh(&mut self) -> Option<DraftAction> {
        let setting = self.rclone.trim();
        let remote = self.remote.trim();
        let stale = self.rclone_found.as_ref().is_none_or(|(s, _)| s != setting)
            || (self.rclone_path().is_some()
                && (self.remotes.is_none()
                    || self.remote_info.as_ref().is_none_or(|(n, _)| n != remote)));
        if !stale || self.looking_up {
            return None;
        }
        self.looking_up = true;
        Some(DraftAction::LookUp {
            setting: setting.to_owned(),
            remote: remote.to_owned(),
        })
    }

    /// Records a lookup. A lookup for other fields is dropped; the next frame starts a new
    /// one.
    pub fn looked_up(&mut self, lookup: setup::Lookup) {
        self.looking_up = false;
        if lookup.setting != self.rclone.trim() {
            return;
        }
        if let Some(Ok(remotes)) = &lookup.remotes {
            if remotes.is_empty() {
                self.new_account = true;
            }
            if self.remote.trim().is_empty()
                && let [only] = remotes.as_slice()
            {
                self.remote.clone_from(&only.name);
            }
        }
        self.rclone_found = Some((lookup.setting, lookup.rclone));
        self.remotes = lookup.remotes;
        if lookup.remote == self.remote.trim() {
            self.remote_info = Some((lookup.remote, lookup.remote_info));
        }
    }

    fn rclone_path(&self) -> Option<PathBuf> {
        match &self.rclone_found {
            Some((_, Ok((path, _)))) => Some(path.clone()),
            _ => None,
        }
    }

    fn findings(&self) -> Findings {
        let key = self.test_key();
        Findings {
            store: self.store,
            rclone: self.rclone_found.as_ref().map(|(_, r)| r.clone()),
            remotes: self.remotes.clone(),
            remote: self.remote.clone(),
            remote_info: self.remote_info.as_ref().and_then(|(_, i)| i.clone()),
            folder: self.folder.clone(),
            test: self
                .test
                .as_ref()
                .filter(|(k, _)| *k == key)
                .map(|(_, t)| t.clone()),
        }
    }

    fn start_test(&mut self) -> Option<DraftAction> {
        let settings = self.settings().ok()?;
        let key = self.test_key();
        self.test = Some((key.clone(), Test::Running));
        Some(DraftAction::Test { settings, key })
    }

    /// Shows the steps. Returns the work the user asked for.
    pub fn ui(&mut self, ui: &mut egui::Ui) -> Option<DraftAction> {
        let lookup = if self.store == Some(StoreKind::Rclone) {
            self.refresh()
        } else {
            None
        };
        let steps = setup::steps(&self.findings());
        let mut auto_test = None;
        if self.auto_test
            && let Some((_, State::Open)) = steps.iter().find(|(s, _)| *s == Step::Folder)
            && steps
                .iter()
                .take_while(|(s, _)| *s != Step::Folder)
                .all(|(_, st)| st.passed())
        {
            self.auto_test = false;
            auto_test = self.start_test();
        }
        let mut action = None;
        for (i, (step, state)) in steps.iter().enumerate() {
            let open = match state {
                State::Locked => false,
                State::Open | State::Failed(_) | State::Warning(_) => true,
                State::Done | State::Checking => self.opened == Some(*step),
            };
            let stroke = match state {
                State::Failed(_) => RED,
                State::Open => ui.visuals().selection.stroke.color,
                _ => ui.visuals().widgets.noninteractive.bg_stroke.color,
            };
            egui::Frame::new()
                .stroke(egui::Stroke::new(1.0, stroke))
                .corner_radius(4.0)
                .inner_margin(egui::Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.header(ui, i + 1, *step, state, open);
                    if open {
                        ui.separator();
                        ui.indent(step.label(), |ui| {
                            if let Some(a) = self.body(ui, *step, state) {
                                action = Some(a);
                            }
                        });
                    }
                });
            ui.add_space(2.0);
        }
        if steps
            .iter()
            .all(|(_, s)| s.passed() && *s != State::Checking)
            && self.store.is_some()
        {
            ui.colored_label(
                GREEN,
                if crate::layout::touch(ui) {
                    "✔ Ready. Open Saves for a game to turn on sync."
                } else {
                    "✔ Ready. Turn on sync per game in the Saves column."
                },
            );
        }
        // One action per frame. A lookup or test that does not run now starts again on a
        // later frame.
        match (action, lookup, auto_test) {
            (Some(action), lookup, auto) => {
                self.looking_up &= lookup.is_none();
                if auto.is_some() {
                    self.test = None;
                    self.auto_test = true;
                }
                Some(action)
            }
            (None, Some(lookup), auto) => {
                if auto.is_some() {
                    self.test = None;
                    self.auto_test = true;
                }
                Some(lookup)
            }
            (None, None, auto) => auto,
        }
    }

    fn header(&mut self, ui: &mut egui::Ui, number: usize, step: Step, state: &State, open: bool) {
        let locked = *state == State::Locked;
        ui.horizontal(|ui| {
            let icon = match state {
                State::Checking => None,
                State::Done => Some(RichText::new("✔").color(GREEN)),
                State::Warning(_) => Some(RichText::new("⚠").color(ORANGE)),
                State::Failed(_) => Some(RichText::new("🗙").color(RED)),
                _ => Some(RichText::new(number.to_string())),
            };
            match icon {
                Some(icon) => ui.label(icon.strong()),
                None => ui.add(egui::Spinner::new().size(12.0)),
            };
            let title = RichText::new(step.label()).strong();
            ui.label(if locked { title.weak() } else { title });
            if state.passed() && !open {
                ui.label(RichText::new(self.summary(step)).small().weak());
            }
            if *state == State::Done {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = if open { "Done" } else { "Change" };
                    if crate::layout::small_button(ui, label).clicked() {
                        self.opened = (!open).then_some(step);
                    }
                });
            }
        });
    }

    fn summary(&self, step: Step) -> String {
        match step {
            Step::Storage => match self.store {
                Some(StoreKind::Rclone) => "Cloud (rclone)".into(),
                Some(StoreKind::Folder) => "Local folder".into(),
                None => "Off".into(),
            },
            Step::Rclone => match &self.rclone_found {
                Some((_, Ok((path, version)))) => format!("rclone {version} · {}", path.display()),
                _ => String::new(),
            },
            Step::Account => self.remote_label(self.remote.trim()),
            Step::Folder => self.folder_path(),
            Step::Device => {
                let name = match self.device.trim() {
                    "" => sync::default_device_name(),
                    name => name.to_owned(),
                };
                let keep = match self.keep.trim() {
                    "" => sync::DEFAULT_KEEP.to_string(),
                    keep => keep.to_owned(),
                };
                format!("{name} · {keep} backups")
            }
        }
    }

    /// Returns `name (Service)` for a remote rclone lists.
    fn remote_label(&self, name: &str) -> String {
        let kind = match &self.remotes {
            Some(Ok(remotes)) => remotes
                .iter()
                .find(|r| r.name == name)
                .map(|r| r.kind.as_str()),
            _ => None,
        };
        match kind {
            Some(kind) => format!("{name} ({})", service_label(kind)),
            None => name.to_owned(),
        }
    }

    fn cloud_folder(&self) -> &str {
        match self.cloud_folder.trim() {
            "" => cloud::DEFAULT_CLOUD_FOLDER,
            folder => folder,
        }
    }

    fn folder_path(&self) -> String {
        match self.store {
            Some(StoreKind::Folder) => Path::new(self.folder.trim())
                .join(self.cloud_folder())
                .display()
                .to_string(),
            _ => format!("{}:{}", self.remote.trim(), self.cloud_folder()),
        }
    }

    fn body(&mut self, ui: &mut egui::Ui, step: Step, state: &State) -> Option<DraftAction> {
        let action = match step {
            Step::Storage => {
                self.storage_ui(ui);
                None
            }
            Step::Rclone => self.rclone_ui(ui),
            Step::Account => self.account_ui(ui, state),
            Step::Folder => self.folder_ui(ui),
            Step::Device => {
                self.device_ui(ui);
                None
            }
        };
        if let State::Failed(problem) = state {
            return problem_ui(ui, problem)
                .then(|| self.start_test())
                .flatten()
                .or(action);
        }
        action
    }

    fn storage_ui(&mut self, ui: &mut egui::Ui) {
        let before = self.store;
        ui.horizontal(|ui| {
            ui.radio_value(&mut self.store, None, "Off");
            ui.radio_value(&mut self.store, Some(StoreKind::Rclone), "Cloud (rclone)");
            ui.radio_value(&mut self.store, Some(StoreKind::Folder), "Local folder");
        });
        ui.label(
            RichText::new("Local folder: a folder another app syncs between devices.")
                .small()
                .weak(),
        );
        if self.store != before {
            self.opened = None;
            self.auto_test = true;
        }
    }

    fn rclone_ui(&mut self, ui: &mut egui::Ui) -> Option<DraftAction> {
        let mut action = None;
        match &self.rclone_found {
            Some((_, Ok((path, version)))) => {
                ui.label(format!("rclone {version} · {}", path.display()));
            }
            Some((_, Err(err))) => {
                ui.colored_label(ORANGE, err);
            }
            None => {}
        }
        if self.installing {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Installing rclone…");
            });
        } else if self.confirm_install {
            let dir = setup::install_dir()
                .map(|d| d.display().to_string())
                .unwrap_or_default();
            ui.label(format!("Download rclone from rclone.org to {dir}?"));
            ui.horizontal(|ui| {
                if ui.button("Install").clicked() {
                    self.confirm_install = false;
                    self.installing = true;
                    self.install_error = None;
                    action = Some(DraftAction::InstallRclone);
                }
                if ui.button("Cancel").clicked() {
                    self.confirm_install = false;
                }
            });
        } else {
            ui.horizontal(|ui| {
                if ui.button("Install…").clicked() {
                    self.confirm_install = true;
                }
                if ui.button("Browse…").clicked() {
                    action = Some(DraftAction::BrowseRclone);
                }
                if ui.button("Retry").clicked() {
                    self.rclone_found = None;
                }
            });
        }
        if let Some(err) = &self.install_error {
            ui.colored_label(RED, format!("Install failed: {err}"));
        }
        action
    }

    fn account_ui(&mut self, ui: &mut egui::Ui, state: &State) -> Option<DraftAction> {
        let mut action = None;
        let remotes = match &self.remotes {
            Some(Ok(remotes)) => remotes.clone(),
            Some(Err(err)) => {
                ui.colored_label(RED, err);
                Vec::new()
            }
            None => Vec::new(),
        };
        let rclone = self.rclone_path()?;
        if !remotes.is_empty() {
            ui.radio_value(&mut self.new_account, false, "Existing account");
        }
        if !self.new_account && !remotes.is_empty() {
            ui.indent("existing", |ui| {
                let selected = match self.remote.trim() {
                    "" => "Choose…".to_owned(),
                    name => self.remote_label(name),
                };
                egui::ComboBox::from_id_salt("account")
                    .selected_text(selected)
                    .show_ui(ui, |ui| {
                        for remote in &remotes {
                            let label =
                                format!("{} ({})", remote.name, service_label(&remote.kind));
                            if ui
                                .selectable_label(self.remote.trim() == remote.name, label)
                                .clicked()
                            {
                                self.remote.clone_from(&remote.name);
                                self.account_error = None;
                                self.change_client = false;
                            }
                        }
                    });
                let info = self
                    .remote_info
                    .as_ref()
                    .filter(|(name, _)| name == self.remote.trim())
                    .and_then(|(_, info)| info.clone());
                let drive = info.as_ref().is_some_and(|i| i.kind == "drive");
                let signed_in = info.as_ref().is_none_or(|i| i.signed_in);
                let shared = matches!(state, State::Warning(_));
                let client = drive && (shared || !signed_in || self.change_client);
                ui.horizontal(|ui| {
                    if !client
                        && !self.remote.trim().is_empty()
                        && ui
                            .add_enabled(!self.signing_in, egui::Button::new("Sign in again…"))
                            .clicked()
                    {
                        self.signing_in = true;
                        action = Some(DraftAction::Reconnect {
                            rclone: rclone.clone(),
                            name: self.remote.trim().to_owned(),
                        });
                    }
                    if drive && signed_in && !shared && !self.change_client {
                        self.change_client = ui.button("Change client ID…").clicked();
                    }
                });
                if client {
                    if let State::Warning(text) = state {
                        ui.horizontal_wrapped(|ui| {
                            ui.colored_label(ORANGE, format!("⚠ {text}"));
                            ui.hyperlink_to("Get your own", cloud::DRIVE_CLIENT_ID_GUIDE);
                        });
                    } else if !signed_in {
                        ui.colored_label(ORANGE, "⚠ Not signed in.");
                    }
                    self.client_fields(ui);
                    let filled = self.client_filled();
                    if ui
                        .add_enabled(filled && !self.signing_in, egui::Button::new("Sign in…"))
                        .clicked()
                    {
                        self.signing_in = true;
                        action = Some(DraftAction::SetDriveClient {
                            rclone: rclone.clone(),
                            name: self.remote.trim().to_owned(),
                            client_id: self.client_id.trim().to_owned(),
                            client_secret: self.client_secret.trim().to_owned(),
                        });
                    }
                }
            });
            ui.radio_value(&mut self.new_account, true, "New account");
        } else if !remotes.is_empty() {
            ui.radio_value(&mut self.new_account, true, "New account");
        }
        if self.new_account {
            ui.indent("new", |ui| {
                let drive = cloud::REMOTE_TYPES[self.service].0 == "drive";
                egui::Grid::new("new-account")
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Service");
                        egui::ComboBox::from_id_salt("service")
                            .selected_text(cloud::REMOTE_TYPES[self.service].1)
                            .show_ui(ui, |ui| {
                                for (i, (_, label)) in cloud::REMOTE_TYPES.iter().enumerate() {
                                    ui.selectable_value(&mut self.service, i, *label);
                                }
                            });
                        ui.end_row();
                        if drive {
                            self.client_rows(ui, true);
                        }
                        ui.label("Name");
                        ui.add(egui::TextEdit::singleline(&mut self.new_name).desired_width(140.0));
                        ui.end_row();
                    });
                let ready = !self.new_name.trim().is_empty()
                    && (!drive || self.client_filled())
                    && !self.signing_in;
                if ui
                    .add_enabled(ready, egui::Button::new("Sign in…"))
                    .clicked()
                {
                    let kind = cloud::REMOTE_TYPES[self.service].0;
                    self.signing_in = true;
                    let options = if drive {
                        vec![
                            ("client_id".to_owned(), self.client_id.trim().to_owned()),
                            (
                                "client_secret".to_owned(),
                                self.client_secret.trim().to_owned(),
                            ),
                        ]
                    } else {
                        Vec::new()
                    };
                    action = Some(DraftAction::CreateRemote {
                        rclone: rclone.clone(),
                        name: self.new_name.trim().to_owned(),
                        kind: kind.to_owned(),
                        options,
                    });
                }
            });
        }
        if self.signing_in {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Waiting for the browser sign-in…");
            });
        }
        if let Some(err) = &self.account_error {
            ui.colored_label(RED, format!("Sign-in failed: {err}"));
        }
        action
    }

    fn client_filled(&self) -> bool {
        !self.client_id.trim().is_empty() && !self.client_secret.trim().is_empty()
    }

    fn client_fields(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("client-id")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| self.client_rows(ui, false));
    }

    /// Shows the client ID and secret as rows of a two-column grid.
    fn client_rows(&mut self, ui: &mut egui::Ui, guide: bool) {
        ui.label("Client ID");
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.client_id).desired_width(240.0));
            if guide {
                ui.hyperlink_to("How to get one", cloud::DRIVE_CLIENT_ID_GUIDE);
            }
        });
        ui.end_row();
        ui.label("Client secret");
        ui.add(
            egui::TextEdit::singleline(&mut self.client_secret)
                .password(true)
                .desired_width(240.0),
        );
        ui.end_row();
    }

    fn folder_ui(&mut self, ui: &mut egui::Ui) -> Option<DraftAction> {
        let mut action = None;
        let running = self
            .test
            .as_ref()
            .is_some_and(|(k, t)| *k == self.test_key() && *t == Test::Running);
        if self.store == Some(StoreKind::Folder) {
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.folder)
                        .hint_text("Synced folder")
                        .desired_width(280.0),
                );
                if ui.button("Browse…").clicked() {
                    action = Some(DraftAction::BrowseFolder);
                }
            });
        }
        ui.horizontal(|ui| {
            if self.store == Some(StoreKind::Rclone) {
                ui.label(format!("{}:", self.remote.trim()));
            } else {
                ui.label("Subfolder");
            }
            ui.add(
                egui::TextEdit::singleline(&mut self.cloud_folder)
                    .hint_text(cloud::DEFAULT_CLOUD_FOLDER)
                    .desired_width(160.0),
            );
            if running {
                ui.spinner();
                ui.label("Testing…");
            } else if ui
                .add_enabled(self.settings().is_ok(), egui::Button::new("Test"))
                .clicked()
            {
                action = self.start_test();
            }
        });
        ui.label(
            RichText::new("Use the same folder on every device.")
                .small()
                .weak(),
        );
        action
    }

    fn device_ui(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("device")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("Name");
                ui.add(
                    egui::TextEdit::singleline(&mut self.device)
                        .hint_text(sync::default_device_name())
                        .desired_width(200.0),
                );
                ui.end_row();
                ui.label("Backups to keep");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.keep)
                            .hint_text(sync::DEFAULT_KEEP.to_string())
                            .desired_width(50.0),
                    );
                    ui.label(RichText::new("per game").small().weak());
                });
                ui.end_row();
                ui.label("Status window");
                ui.checkbox(&mut self.status_window, "Show after every sync")
                    .on_hover_text("Off: it opens only for problems and questions.");
                ui.end_row();
            });
    }
}

/// Shows a failed check. Returns true when Retry was clicked.
fn problem_ui(ui: &mut egui::Ui, problem: &Problem) -> bool {
    let mut retry = false;
    egui::Frame::new()
        .fill(Color32::from_rgb(42, 29, 29))
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!("Test failed: {}", problem.cause))
                        .color(RED)
                        .strong(),
                );
                ui.label(&problem.fix);
            });
            ui.label(RichText::new(&problem.detail).small().weak());
            ui.horizontal(|ui| {
                retry = crate::layout::small_button(ui, "Retry").clicked();
                if crate::layout::small_button(ui, "Copy error").clicked() {
                    ui.ctx().copy_text(problem.detail.clone());
                }
            });
        });
    retry
}

/// Returns the service name for an rclone backend type, such as `Google Drive` for `drive`.
fn service_label(kind: &str) -> &str {
    cloud::REMOTE_TYPES
        .iter()
        .find(|(k, _)| *k == kind)
        .map_or(kind, |(_, label)| label)
}
