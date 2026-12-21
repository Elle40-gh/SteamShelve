//! Save folder search and browse controls.

use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::SystemTime;

use eframe::egui::{self, RichText};
use steamshelve_core::saves::{
    Folders, Manifest,
    discovery::{self, Report},
};

use crate::sync_ui::{ORANGE, SavesAction, short_time};

static NEXT_SCAN: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub struct Discovery {
    query: String,
    /// The query and its matching titles.
    matches: Option<(String, Vec<String>)>,
    pub title: Option<String>,
    since: Option<SystemTime>,
    pub scan_id: u64,
    cancel: Option<Arc<AtomicBool>>,
    pub report: Option<Report>,
}

impl Drop for Discovery {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Discovery {
    pub fn finished(&mut self, scan_id: u64, report: Report) {
        if self.scan_id == scan_id {
            self.cancel = None;
            self.report = Some(report);
        }
    }

    pub fn title_ui(&mut self, ui: &mut egui::Ui, manifest: Option<&Manifest>) -> bool {
        let mut changed = false;
        egui::CollapsingHeader::new("Search save list").show(ui, |ui| {
            let Some(manifest) = manifest else {
                ui.label("Save list is loading");
                return;
            };
            let label = ui.label("Game title");
            ui.add(egui::TextEdit::singleline(&mut self.query).desired_width(ui.available_width()))
                .labelled_by(label.id);
            if !self.query.trim().is_empty() {
                if self.matches.as_ref().is_none_or(|(q, _)| *q != self.query) {
                    let titles = manifest
                        .search(&self.query)
                        .into_iter()
                        .map(|g| g.title.clone())
                        .collect();
                    self.matches = Some((self.query.clone(), titles));
                }
                let titles = self.matches.as_ref().map_or(&[][..], |(_, t)| t);
                if titles.is_empty() {
                    ui.label("No matches");
                }
                for title in titles {
                    if ui
                        .selectable_label(self.title.as_ref() == Some(title), title)
                        .clicked()
                    {
                        self.title = Some(title.clone());
                        changed = true;
                    }
                }
            }
            if self.title.is_some() && ui.button("Use shortcut title").clicked() {
                self.title = None;
                changed = true;
            }
        });
        changed
    }

    /// Shows the location menu as `browse`, with `current` as its first entry when set.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        folders: &Folders,
        names: Vec<String>,
        picked: &mut Option<PathBuf>,
        browse: &str,
        current: Option<&Path>,
    ) -> Option<SavesAction> {
        let mut action = None;
        let mut selected = None;
        ui.menu_button(browse, |ui| {
            if let Some(current) = current
                && ui.button("Current location").clicked()
            {
                action = Some(SavesAction::Browse(discovery::browse_start(
                    current,
                    &folders.base,
                )));
                ui.close();
            }
            for location in discovery::locations(folders) {
                if ui.button(location.label).clicked() {
                    action = Some(SavesAction::Browse(discovery::browse_start(
                        &location.path,
                        &folders.base,
                    )));
                    ui.close();
                }
            }
        });
        egui::CollapsingHeader::new("Find save locations").show(ui, |ui| {
            if let Some(cancel) = &self.cancel {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Searching…");
                    if ui.button("Cancel").clicked() {
                        cancel.store(true, Ordering::Relaxed);
                    }
                });
            } else {
                let mut since = None;
                let mut search = ui.button("Find matching folders").clicked();
                if self.since.is_none() && ui.button("Find recent files…").clicked() {
                    self.since = Some(SystemTime::now());
                    self.report = None;
                }
                if let Some(start) = self.since {
                    ui.label("Create a save, close the game, then search.");
                    ui.horizontal(|ui| {
                        if ui.button("Search recent files").clicked() {
                            since = Some(start);
                            search = true;
                        }
                        if ui.button("Reset time").clicked() {
                            self.since = Some(SystemTime::now());
                            self.report = None;
                        }
                    });
                }
                if search {
                    let cancel = Arc::new(AtomicBool::new(false));
                    self.scan_id = NEXT_SCAN.fetch_add(1, Ordering::Relaxed);
                    self.cancel = Some(cancel.clone());
                    self.report = None;
                    action = Some(SavesAction::Discover {
                        folders: Box::new(folders.clone()),
                        names,
                        since,
                        cancel,
                        scan_id: self.scan_id,
                    });
                }
            }
            if let Some(report) = &self.report {
                if report.canceled {
                    ui.label("Search canceled");
                } else if report.candidates.is_empty() {
                    ui.label("No save locations found");
                }
                if report.limited {
                    ui.colored_label(
                        ORANGE,
                        "Search limit reached. Results and counts may be incomplete.",
                    );
                }
                if report.unreadable > 0 {
                    ui.colored_label(
                        ORANGE,
                        "Some folders could not be read. Check their permissions.",
                    );
                }
                if !report.candidates.is_empty() {
                    ui.label("Check the files before using a location.");
                }
                for candidate in &report.candidates {
                    ui.group(|ui| {
                        ui.add(egui::Label::new(candidate.path.display().to_string()).wrap());
                        let mut text = crate::table::count(candidate.files, "file");
                        if let Some(time) = candidate.modified
                            && let Ok(timestamp) = jiff::Timestamp::try_from(time)
                        {
                            text.push_str(&format!(" · {}", short_time(&timestamp.to_string())));
                        }
                        ui.label(RichText::new(text).small());
                        ui.horizontal(|ui| {
                            if ui.button("Open").clicked() {
                                let folder = discovery::browse_start(
                                    &candidate.path,
                                    candidate.path.parent().unwrap_or(Path::new(".")),
                                );
                                let _ = crate::sync_ui::open_folder(&folder);
                            }
                            if ui.button("Use this location").clicked() {
                                selected = Some(candidate.path.clone());
                            }
                        });
                    });
                }
            }
        });
        if let Some(path) = selected {
            *picked = Some(path);
            self.report = None;
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{Harness, kittest::Queryable};
    use steamshelve_core::saves::{Platform, discovery::Candidate};

    #[test]
    fn choosing_a_candidate_selects_its_path_and_clears_the_results() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Saves");
        let folders = Folders::new(
            Platform::Proton,
            dir.path().to_path_buf(),
            Some(&dir.path().join("prefix")),
        );
        let discovery = Discovery {
            matches: None,
            report: Some(Report {
                candidates: vec![Candidate {
                    path: path.clone(),
                    files: 2,
                    modified: None,
                }],
                ..Default::default()
            }),
            query: String::new(),
            title: None,
            since: None,
            scan_id: 0,
            cancel: None,
        };
        let mut harness = Harness::builder()
            .with_size(egui::vec2(400.0, 600.0))
            .build_ui_state(
                |ui, state: &mut (Discovery, Option<PathBuf>, Option<SavesAction>)| {
                    if let Some(action) = state.0.ui(
                        ui,
                        &folders,
                        vec!["Game".into()],
                        &mut state.1,
                        "Browse…",
                        None,
                    ) {
                        state.2 = Some(action);
                    }
                },
                (discovery, None, None),
            );
        harness.get_by_label("Find save locations").click();
        harness.run();
        harness.get_by_label("Use this location").click();
        harness.run();
        assert_eq!(harness.state().1, Some(path));
        assert!(harness.state().0.report.is_none());
        assert!(harness.state().2.is_none());
    }
}
