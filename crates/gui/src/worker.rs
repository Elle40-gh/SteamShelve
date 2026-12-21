//! Background work for the GUI. Every job runs on its own thread, sends one or more
//! [`Msg`]s, and asks egui to repaint so the UI thread reads them on the next frame.

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use eframe::egui;
use steamshelve_core::apply::Report;
use steamshelve_core::art::{ArtGame, ArtImage, ArtKind, ArtReport};
use steamshelve_core::saves::Manifest;
use steamshelve_core::scan::FoundGame;
use steamshelve_core::steam;
use steamshelve_core::sync::{Check, GameInfo, Outcome, RevisionInfo};

const STEAM_POLL_INTERVAL: Duration = Duration::from_secs(2);

pub enum Msg {
    SteamRunning(bool),
    AppImageInstalled(Result<PathBuf, String>),
    SteamShelveAdded(Result<bool, String>),
    SteamShelveArtApplied(Result<(), String>),
    PickedFolders(Vec<PathBuf>),
    PickedFiles(Vec<PathBuf>),
    GameDiscovery(
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        crate::discovery_ui::Result,
    ),
    PickedSteamDir(PathBuf),
    /// A new executable for the shortcut with this key and app ID.
    PickedExe {
        key: String,
        app_id: u32,
        exe: PathBuf,
    },
    Scanned {
        folder: PathBuf,
        games: Vec<FoundGame>,
    },
    /// The SteamGridDB title found for the row with this executable, checked as `name`.
    TitleChecked {
        exe: PathBuf,
        name: String,
        result: Result<Option<String>, String>,
    },
    /// Missing art fetched for the shortcut with this key and app ID.
    ArtFetched {
        key: String,
        app_id: u32,
        result: Result<ArtReport, String>,
    },
    /// SteamGridDB matches for the art panel's search `request`.
    ArtMatches {
        request: u64,
        result: Result<Vec<ArtGame>, String>,
    },
    /// The `kind` images for the art panel's image list `request`.
    ArtImages {
        request: u64,
        kind: ArtKind,
        result: Result<Vec<ArtImage>, String>,
    },
    /// The portrait preview for the Import card of the game named `name`.
    Preview {
        name: String,
        result: crate::app::Preview,
    },
    /// A decoded image for the art panel, by its `Thumbs` key.
    Thumb {
        key: String,
        result: Result<egui::ColorImage, String>,
    },
    /// Art the art panel put into the slots of the shortcut with this key and app ID.
    ArtReplaced {
        key: String,
        app_id: u32,
        result: Result<ArtReport, String>,
    },
    Progress(String),
    Imported(Result<Report, String>),
    /// The save sync check of the game with this sync ID.
    SyncChecked {
        id: String,
        result: Result<Check, String>,
    },
    /// A sync, conflict resolution or restore of the game with this sync ID finished.
    /// `what` names it for messages.
    SyncDone {
        id: String,
        what: String,
        result: Result<Outcome, String>,
        /// The check after a sync, when the job made one.
        check: Option<Check>,
    },
    /// Save sync was turned on for the shortcut with this key and app ID.
    SyncEnabled {
        key: String,
        app_id: u32,
        id: String,
        result: Result<Outcome, String>,
    },
    /// The save folder of a synced game was changed on this device.
    SaveFolderChanged {
        key: String,
        app_id: u32,
        id: String,
        result: Result<(), String>,
    },
    CloudGames {
        key: String,
        app_id: u32,
        result: Result<std::collections::BTreeMap<String, GameInfo>, String>,
    },
    Revisions {
        id: String,
        result: Result<Vec<RevisionInfo>, String>,
    },
    /// The save list, or `None` when it was never downloaded.
    Manifest(Result<Option<std::sync::Arc<Manifest>>, String>),
    /// A save folder picked for the Saves panel of the shortcut with this key and app ID.
    PickedSaveFolder {
        key: String,
        app_id: u32,
        dir: PathBuf,
    },
    PickedRclone(PathBuf),
    SavesDiscovered {
        key: String,
        app_id: u32,
        scan_id: u64,
        report: steamshelve_core::saves::discovery::Report,
    },
    Transfer(crate::transfer_ui::Message),
    PickedSyncFolder(PathBuf),
    /// rclone created the remote with this name.
    RemoteCreated(Result<String, String>),
    /// rclone set the client ID on the remote with this name.
    RemoteUpdated(Result<String, String>),
    /// rclone and its remotes were looked up for the Settings window.
    SetupLookedUp(steamshelve_core::setup::Lookup),
    /// The rclone install finished with the program path.
    RcloneInstalled(Result<std::path::PathBuf, String>),
    /// The cloud folder test for these settings finished.
    SetupTested {
        key: crate::setup_ui::TestKey,
        result: Result<(), steamshelve_core::setup::Problem>,
    },
}

#[derive(Clone)]
pub struct Worker {
    tx: Sender<Msg>,
    ctx: egui::Context,
}

impl Worker {
    pub fn new(tx: Sender<Msg>, ctx: egui::Context) -> Self {
        Self { tx, ctx }
    }

    /// Sends `msg` and wakes the UI. Returns false once the UI is gone.
    pub fn send(&self, msg: Msg) -> bool {
        let ok = self.tx.send(msg).is_ok();
        self.ctx.request_repaint();
        ok
    }

    /// Runs `job` on a new thread and sends the message it returns, if any.
    pub fn spawn(&self, job: impl FnOnce(&Worker) -> Option<Msg> + Send + 'static) {
        let worker = self.clone();
        thread::spawn(move || {
            if let Some(msg) = job(&worker) {
                worker.send(msg);
            }
        });
    }

    /// Sends [`Msg::SteamRunning`] now and whenever the state changes, until the UI is
    /// gone.
    pub fn watch_steam(&self) {
        let worker = self.clone();
        thread::spawn(move || {
            let mut last = None;
            loop {
                let running = steam::is_steam_running();
                if last != Some(running) {
                    if !worker.send(Msg::SteamRunning(running)) {
                        return;
                    }
                    last = Some(running);
                }
                thread::sleep(STEAM_POLL_INTERVAL);
            }
        });
    }
}
