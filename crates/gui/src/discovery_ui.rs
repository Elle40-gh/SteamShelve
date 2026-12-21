//! Shows game discovery locations and scan progress.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui;
use steamshelve_core::discovery;

use crate::worker::{Msg, Worker};

pub enum Result {
    Locations(discovery::Locations),
    Folder(PathBuf),
    Games(discovery::Scan),
}

pub struct Discovery {
    pub cancel: Arc<AtomicBool>,
    folders: Vec<(PathBuf, bool)>,
    loading: bool,
    scanning: bool,
    limited: bool,
}

impl Discovery {
    pub fn open(worker: &Worker) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let job = cancel.clone();
        worker.spawn(move |_| {
            let result = discovery::locations(&job);
            Some(Msg::GameDiscovery(job, Result::Locations(result)))
        });
        Self {
            cancel,
            folders: Vec::new(),
            loading: true,
            scanning: false,
            limited: false,
        }
    }

    pub fn locations(&mut self, locations: discovery::Locations) {
        self.loading = false;
        self.limited = locations.limited;
        self.folders = locations.folders.into_iter().map(|p| (p, true)).collect();
    }

    pub fn folder(&mut self, path: PathBuf) {
        let path = dunce::canonicalize(&path).unwrap_or(path);
        if !self.folders.iter().any(|(p, _)| p == &path) {
            self.folders.push((path, true));
        }
    }

    /// Returns true when the window closes.
    pub fn ui(&mut self, ctx: &egui::Context, worker: &Worker) -> bool {
        let mut close = false;
        egui::Modal::new(egui::Id::unique("game-discovery")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 48.0).clamp(180.0, 580.0));
            ui.heading("Find games");
            if self.loading || self.scanning {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(if self.loading {
                        "Finding locations…"
                    } else {
                        "Scanning…"
                    });
                });
            } else {
                ui.label("Scan locations");
                if self.folders.is_empty() {
                    ui.label("No common game folders found.");
                }
                if self.limited {
                    ui.label("Location limit reached. Add any missing folders.");
                }
                egui::ScrollArea::vertical()
                    .max_height(300.0)
                    .show(ui, |ui| {
                        for (folder, selected) in &mut self.folders {
                            ui.checkbox(selected, folder.display().to_string());
                        }
                    });
                if ui.button("Add folder…").clicked() {
                    let job = self.cancel.clone();
                    worker.spawn(move |_| {
                        rfd::FileDialog::new()
                            .pick_folder()
                            .map(|p| Msg::GameDiscovery(job, Result::Folder(p)))
                    });
                }
                ui.label("Review found games in Import.");
            }
            ui.separator();
            ui.horizontal(|ui| {
                if !self.loading
                    && !self.scanning
                    && ui
                        .add_enabled(
                            self.folders.iter().any(|(_, selected)| *selected),
                            egui::Button::new("Scan"),
                        )
                        .clicked()
                {
                    self.scanning = true;
                    let folders: Vec<_> = self
                        .folders
                        .iter()
                        .filter(|(_, s)| *s)
                        .map(|(p, _)| p.clone())
                        .collect();
                    let job = self.cancel.clone();
                    worker.spawn(move |_| {
                        let result = discovery::scan(&folders, &job);
                        Some(Msg::GameDiscovery(job, Result::Games(result)))
                    });
                }
                if ui.button("Cancel").clicked() {
                    close = true;
                }
            });
        });
        if close {
            self.cancel.store(true, Ordering::Relaxed);
        }
        close
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{Harness, kittest::Queryable};

    fn panel() -> Discovery {
        Discovery {
            cancel: Arc::new(AtomicBool::new(false)),
            folders: vec![(PathBuf::from("/mnt/Games"), true)],
            loading: false,
            scanning: false,
            limited: false,
        }
    }

    #[test]
    fn cancel_stops_discovery() {
        let panel = panel();
        let cancel = panel.cancel.clone();
        let (tx, _) = std::sync::mpsc::channel();
        let mut harness = Harness::new_ui_state(
            move |ui, panel: &mut Discovery| {
                panel.ui(ui.ctx(), &Worker::new(tx.clone(), ui.ctx().clone()));
            },
            panel,
        );
        harness.get_by_label("Cancel").click();
        harness.run();
        assert!(cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn scan_uses_selected_locations() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("game.exe"), []).unwrap();
        let mut panel = panel();
        panel.folders = vec![
            (temp.path().to_owned(), true),
            (temp.path().join("missing"), false),
        ];
        let (tx, rx) = std::sync::mpsc::channel();
        let mut harness = Harness::new_ui_state(
            move |ui, panel: &mut Discovery| {
                panel.ui(ui.ctx(), &Worker::new(tx.clone(), ui.ctx().clone()));
            },
            panel,
        );
        harness.get_by_label("Scan").click();
        harness.run_steps(2);
        let Msg::GameDiscovery(_, Result::Games(report)) =
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap()
        else {
            panic!("missing scan result")
        };
        assert_eq!(report.libraries.len(), 1);
        assert_eq!(report.libraries[0].1.len(), 1);
    }

    #[test]
    #[ignore = "writes screenshots; needs STEAMSHELVE_LAYOUT_OUT"]
    fn layout_game_discovery() {
        let out = PathBuf::from(std::env::var_os("STEAMSHELVE_LAYOUT_OUT").unwrap());
        std::fs::create_dir_all(&out).unwrap();
        for width in [320.0, 700.0] {
            let (tx, _) = std::sync::mpsc::channel();
            let mut panel = panel();
            panel
                .folders
                .push((PathBuf::from("/run/media/deck/SD Card/GOG Games"), true));
            let mut harness = Harness::builder()
                .with_size(egui::vec2(width, 600.0))
                .build_ui_state(
                    move |ui, panel: &mut Discovery| {
                        panel.ui(ui.ctx(), &Worker::new(tx.clone(), ui.ctx().clone()));
                    },
                    panel,
                );
            harness.run();
            harness
                .render()
                .unwrap()
                .save(out.join(format!("game-discovery-{width}.png")))
                .unwrap();
        }
    }
}
