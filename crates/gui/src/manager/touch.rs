//! Shows shortcuts, their Details page and the save footer with touch controls.

use super::*;
use crate::layout;

/// Size of the portrait on the Details page.
const COVER: egui::Vec2 = egui::vec2(200.0, 300.0);
/// Page width from which the Details page shows the portrait.
const COVER_MIN_WIDTH: f32 = 900.0;

/// A touch dialog of the Shortcuts tab.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Sheet {
    View,
    Tools,
}

impl Manager {
    pub(super) fn touch_ui(
        &mut self,
        ui: &mut egui::Ui,
        editable: bool,
        source: Option<&Arc<SteamGridDb>>,
        thumbs: &mut Thumbs,
        worker: &Worker,
        sync: &SyncView,
    ) -> Option<Action> {
        let mut action = None;
        let groups = self.groups();
        let shown: usize = groups.iter().map(|(_, rows)| rows.len()).sum();
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Search names…")
                    .desired_width((ui.available_width() - 390.0).clamp(140.0, 360.0)),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.selectable_value(&mut self.grid_view, true, "⊞ Grid");
                ui.selectable_value(&mut self.grid_view, false, "☰ List");
                if ui.button("Tools").clicked() {
                    self.touch_sheet = Some(Sheet::Tools);
                }
                let view = if shown == self.rows.len() {
                    "View · All".to_owned()
                } else {
                    format!("View · {shown} of {}", self.rows.len())
                };
                if ui.button(view).clicked() {
                    self.touch_sheet = Some(Sheet::View);
                }
            });
        });
        if let Some((done, total)) = self.fetching {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!("Fetching art {done}/{total}"));
            });
        }
        if self.rows.is_empty() {
            ui.label("This Steam user has no non-Steam shortcuts.");
        } else if self.grid_view {
            let mut toggle = None;
            if let Some(a) = self.cards_ui(ui, &groups, &mut toggle, source, thumbs, worker) {
                action = Some(a);
            }
            if let Some(state) = toggle {
                self.toggle_group(state);
            }
        } else if let Some(a) = self.touch_list(ui, &groups, thumbs, worker, sync) {
            action = Some(a);
        }
        match self.touch_sheet {
            Some(Sheet::View) => {
                if layout::sheet(ui.ctx(), "View", |ui| self.view_sheet(ui)) {
                    self.touch_sheet = None;
                }
            }
            Some(Sheet::Tools) => {
                let mut picked = None;
                let closed = layout::sheet(ui.ctx(), "Tools", |ui| {
                    picked = self.tools_sheet(ui, editable, source.is_some(), sync);
                });
                if closed || picked.is_some() {
                    self.touch_sheet = None;
                }
                if let Some(a) = picked.flatten() {
                    action = Some(a);
                }
            }
            None => {}
        }
        action
    }

    fn toggle_group(&mut self, state: State) {
        if let Some(pos) = self.collapsed.iter().position(|s| *s == state) {
            self.collapsed.remove(pos);
        } else {
            self.collapsed.push(state);
        }
    }

    fn touch_list(
        &mut self,
        ui: &mut egui::Ui,
        groups: &[(Option<State>, Vec<usize>)],
        thumbs: &mut Thumbs,
        worker: &Worker,
        sync: &SyncView,
    ) -> Option<Action> {
        let mut action = None;
        let mut toggle = None;
        let thumb = if layout::compact(ui.ctx()) {
            egui::vec2(28.0, 42.0)
        } else {
            egui::vec2(40.0, 60.0)
        };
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
                        let label = format!("{arrow} {} · {}", short_state(state), indices.len());
                        if ui
                            .add(egui::Button::new(RichText::new(label).strong()).frame(false))
                            .clicked()
                        {
                            toggle = Some(state);
                        }
                        if self.collapsed.contains(&state) {
                            continue;
                        }
                    }
                    for &i in indices {
                        let row = &self.rows[i];
                        let mut opened = false;
                        let response = ui
                            .push_id((&row.entry.key, row.entry.app_id), |ui| {
                                layout::row(ui, &row.name, |ui| {
                                    if row.remove {
                                        ui.multiply_opacity(0.5);
                                    }
                                    opened |= match &row.portrait {
                                        Some(path) => thumbs.show_file(ui, worker, path, thumb),
                                        None => crate::art_panel::frame(ui, thumb).1,
                                    }
                                    .clicked();
                                    ui.vertical(|ui| {
                                        ui.set_width((ui.available_width() - 30.0).max(80.0));
                                        ui.add(
                                            egui::Label::new(RichText::new(&row.name).strong())
                                                .truncate()
                                                .selectable(false),
                                        );
                                        self.row_meta(ui, row, sync);
                                    });
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| ui.label(RichText::new("›").color(Color32::GRAY)),
                                    );
                                })
                            })
                            .inner;
                        if response.clicked() || opened {
                            action = Some(Action::OpenGame {
                                key: row.entry.key.clone(),
                                app_id: row.entry.app_id,
                            });
                        }
                        ui.separator();
                    }
                }
                if groups.iter().all(|(_, rows)| rows.is_empty()) {
                    ui.label("No shortcuts match the search and filters.");
                }
            });
        if let Some(state) = toggle {
            self.toggle_group(state);
        }
        action
    }

    /// Shows the state, save sync, presets and last played of `row` on one line.
    fn row_meta(&self, ui: &mut egui::Ui, row: &Row, sync: &SyncView) {
        let (state, color) = row.state_text();
        let (saves, saves_color) = sync
            .state(row.sync.as_ref(), row.launcher, row.entry.app_id)
            .label();
        let mut job = egui::text::LayoutJob::default();
        let font = egui::TextStyle::Small.resolve(ui.style());
        let gray = Color32::GRAY;
        let mut add = |text: &str, color: Color32| {
            job.append(text, 0.0, egui::TextFormat::simple(font.clone(), color));
        };
        add(state, color);
        add(" · Saves: ", gray);
        add(saves, saves_color);
        let presets: Vec<&str> = row
            .options_presets
            .iter()
            .filter_map(|&i| self.presets.get(i))
            .map(|p| p.name.as_str())
            .collect();
        if !presets.is_empty() {
            add(&format!(" · {}", presets.join(", ")), gray);
        }
        add(
            &format!(" · Played {}", last_played(row.entry.last_played)),
            gray,
        );
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        job.wrap.max_width = ui.available_width();
        ui.add(egui::Label::new(job).selectable(false));
    }

    fn view_sheet(&mut self, ui: &mut egui::Ui) {
        let mut counts = [0usize; 3];
        for row in &self.rows {
            counts[Self::state_index(row.entry.state)] += 1;
        }
        let pending = self.pending();
        let attention = self
            .rows
            .iter()
            .filter(|r| {
                r.sync
                    .as_ref()
                    .is_some_and(|w| self.attention.contains(&w.sync_id))
            })
            .count();
        layout::section(ui, "Show");
        ui.horizontal_wrapped(|ui| {
            for (i, label) in ["Broken", "Duplicate", "OK"].into_iter().enumerate() {
                ui.toggle_value(&mut self.shown[i], format!("{label} {}", counts[i]));
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.toggle_value(&mut self.only_changed, format!("Only changed {pending}"));
            ui.toggle_value(
                &mut self.only_attention,
                format!("Sync needs attention {attention}"),
            );
        });
        layout::section(ui, "Group");
        ui.checkbox(&mut self.grouped, "Group by state");
        layout::section(ui, "Sort by");
        ui.horizontal_wrapped(|ui| {
            for (sort, label) in [
                (Sort::Name, "Name"),
                (Sort::State, "State"),
                (Sort::LastPlayed, "Last played"),
            ] {
                ui.selectable_value(&mut self.sort, sort, label);
            }
            ui.checkbox(&mut self.ascending, "Ascending");
        });
    }

    /// Shows the tool list. Returns `Some` when a tool was picked, with the action it asks
    /// for.
    fn tools_sheet(
        &mut self,
        ui: &mut egui::Ui,
        editable: bool,
        has_key: bool,
        sync: &SyncView,
    ) -> Option<Option<Action>> {
        let shown: Vec<usize> = self
            .groups()
            .into_iter()
            .flat_map(|(_, rows)| rows)
            .collect();
        let busy_note = "An import is running";
        let wanted: Vec<_> = shown
            .iter()
            .map(|&i| &self.rows[i])
            .filter(|r| (!r.art_missing.is_empty() || r.icon_unlinked()) && !r.remove)
            .map(|r| {
                (
                    r.entry.key.clone(),
                    r.entry.app_id,
                    r.name.trim().to_owned(),
                )
            })
            .collect();
        let fetch_note = if !has_key {
            "Set a SteamGridDB API key in Settings"
        } else if self.fetching.is_some() {
            "Fetching…"
        } else if !editable {
            busy_note
        } else {
            "Fills empty slots of shown shortcuts"
        };
        if layout::sheet_item(
            ui,
            editable && has_key && self.fetching.is_none() && !wanted.is_empty(),
            format!("Fetch missing art ({})", wanted.len()),
            fetch_note,
        )
        .clicked()
        {
            self.fetching = Some((0, wanted.len()));
            return Some(Some(Action::FetchArt(wanted)));
        }
        let duplicates = self
            .rows
            .iter()
            .filter(|r| r.entry.state == State::Duplicate && !r.remove)
            .count();
        if layout::sheet_item(
            ui,
            editable && duplicates > 0,
            format!("Remove duplicates ({duplicates})"),
            if editable {
                "Keeps the most recently played copy"
            } else {
                busy_note
            },
        )
        .clicked()
        {
            for row in &mut self.rows {
                if row.entry.state == State::Duplicate {
                    row.remove = true;
                }
            }
            return Some(None);
        }
        let note = if editable { "" } else { busy_note };
        if layout::sheet_item(ui, editable, "Apply a preset to shown shortcuts…", note).clicked()
        {
            self.apply_preset = Some((0, true));
            return Some(None);
        }
        if layout::sheet_item(ui, editable, "Edit presets…", note).clicked() {
            self.presets_draft = Some((self.presets.clone(), None));
            return Some(None);
        }
        let synced: Vec<String> = shown
            .iter()
            .filter_map(|&i| self.rows[i].sync.as_ref())
            .filter(|w| sync.local.contains_key(&w.sync_id) && !sync.playing.contains(&w.sync_id))
            .map(|w| w.sync_id.clone())
            .collect();
        if layout::sheet_item(
            ui,
            !synced.is_empty() && sync.busy.is_empty(),
            format!("Sync now ({})", synced.len()),
            "Skips conflicts and running games",
        )
        .clicked()
        {
            return Some(Some(Action::SyncNow(synced)));
        }
        if layout::sheet_item(ui, true, "Backups…", "").clicked() {
            return Some(Some(Action::OpenBackups));
        }
        if layout::sheet_item(ui, true, "Refresh", "Keeps unsaved changes").clicked() {
            return Some(Some(Action::Refresh));
        }
        None
    }

    /// Shows the Details page of the shortcut `key`, with its portrait in wide windows.
    /// Returns the action it asks for.
    pub fn touch_details(
        &mut self,
        ui: &mut egui::Ui,
        key: &str,
        app_id: u32,
        editable: bool,
        thumbs: &mut Thumbs,
        worker: &Worker,
    ) -> Option<Action> {
        let i = self
            .rows
            .iter()
            .position(|r| r.entry.key == key && r.entry.app_id == app_id)?;
        let presets = &self.presets;
        let row = &mut self.rows[i];
        let portrait = row.portrait.clone();
        let mut action = None;
        let mut details = |ui: &mut egui::Ui| {
            let (state, color) = row.state_text();
            ui.colored_label(color, state);
            ui.add_enabled_ui(editable && !row.remove, |ui| {
                layout::section(ui, "Shortcut");
                let label = ui.label("Name");
                let response = ui
                    .add(
                        egui::TextEdit::singleline(&mut row.name)
                            .desired_width(ui.available_width()),
                    )
                    .labelled_by(label.id);
                if response.lost_focus() {
                    row.sorted_name.clone_from(&row.name);
                }
                if let Some((checked, check)) = &row.title
                    && *checked == row.name
                    && let Some(title) = title_check_ui(ui, check, true)
                {
                    row.title = Some((title.clone(), TitleCheck::Same));
                    row.sorted_name.clone_from(&title);
                    row.name = title;
                }
                ui.label("Executable");
                ui.horizontal(|ui| {
                    if ui.button("Change…").clicked() {
                        action = Some(Action::BrowseExe {
                            key: key.to_owned(),
                            app_id,
                            dir: browse_dir(row),
                        });
                    }
                    let exe = row
                        .exe
                        .as_ref()
                        .map_or_else(|| row.entry.exe.clone(), |p| p.display().to_string());
                    ui.add(egui::Label::new(RichText::new(exe).small()).wrap());
                });
                layout::section(ui, "Launch options");
                options_ui(
                    ui,
                    row,
                    presets,
                    true,
                    egui::vec2(ui.available_width(), layout::TARGET),
                );
            });
            layout::section(ui, "Steam");
            ui.label(format!("App ID {}", row.entry.app_id));
            ui.label(format!(
                "Last played {}",
                last_played(row.entry.last_played)
            ));
            layout::section(ui, "Changes");
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(editable && row.changed(), egui::Button::new("Undo changes"))
                    .clicked()
                {
                    row.revert(presets);
                }
                if !row.remove
                    && ui
                        .add_enabled(
                            editable,
                            egui::Button::new(RichText::new("Remove shortcut").color(RED)),
                        )
                        .clicked()
                {
                    row.remove = true;
                }
            });
            if !editable {
                ui.colored_label(ORANGE, "An import is running.");
            }
        };
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                if ui.available_width() < COVER_MIN_WIDTH {
                    details(ui);
                    return;
                }
                ui.horizontal_top(|ui| {
                    match &portrait {
                        Some(path) => thumbs.show_file(ui, worker, path, COVER),
                        None => crate::art_panel::frame(ui, COVER).1,
                    };
                    ui.add_space(12.0);
                    ui.vertical(|ui| details(ui));
                });
            });
        action
    }

    /// Shows the save summary on the left and Save and Discard on the right. Shows the
    /// reason saving is blocked as text.
    pub(super) fn touch_footer(
        &mut self,
        ui: &mut egui::Ui,
        save_block: Option<&str>,
        can_close: bool,
    ) {
        let pending = self.pending();
        if pending == 0 && layout::compact(ui.ctx()) {
            ui.label(table::count(self.rows.len(), "shortcut"));
            return;
        }
        ui.horizontal(|ui| {
            ui.label(format!(
                "{} · {} changed",
                table::count(self.rows.len(), "shortcut"),
                pending
            ));
            if pending > 0
                && let Some(reason) = save_block.filter(|_| !can_close)
            {
                ui.colored_label(ORANGE, reason);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = RichText::new(format!("Save {}", table::count(pending, "change")));
                if ui
                    .add_enabled(
                        pending > 0 && (save_block.is_none() || can_close),
                        egui::Button::new(label.strong()),
                    )
                    .clicked()
                {
                    self.confirm = Some(false);
                }
                if ui
                    .add_enabled(pending > 0, egui::Button::new("Discard"))
                    .clicked()
                {
                    self.discard();
                }
            });
        });
    }
}

fn short_state(state: State) -> &'static str {
    match state {
        State::Broken => "Broken",
        State::Duplicate => "Duplicate",
        State::Ok => "OK",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{Harness, kittest::Queryable};
    use steamshelve_core::shortcuts::{NewShortcut, ShortcutsFile};

    fn manager(dir: &Path) -> Manager {
        let mut file = ShortcutsFile::default();
        file.add(&NewShortcut {
            name: "Game".into(),
            exe: dir.join("game.exe"),
            start_dir: dir.to_path_buf(),
            icon: None,
        });
        let mut manager = Manager::new();
        manager.load(&file, file.to_bytes(), &[], dir);
        manager
    }

    #[test]
    fn tapping_a_row_opens_its_page() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(dir.path());
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut harness = Harness::builder()
            .with_size(egui::vec2(800.0, 560.0))
            .build_ui_state(
                move |ui, state: &mut (Manager, Option<Action>, Thumbs)| {
                    crate::layout::configure(ui.ctx(), true);
                    ui.set_style(ui.ctx().global_style());
                    let worker = Worker::new(tx.clone(), ui.ctx().clone());
                    if let Some(a) = state.0.touch_ui(
                        ui,
                        true,
                        None,
                        &mut state.2,
                        &worker,
                        &SyncView::default(),
                    ) {
                        state.1 = Some(a);
                    }
                },
                (manager, None, Thumbs::new()),
            );
        harness.get_by_label("Game").click();
        harness.run();
        assert!(matches!(harness.state().1, Some(Action::OpenGame { .. })));
    }

    #[test]
    fn removing_and_undoing_a_shortcut_keeps_the_file_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(dir.path());
        let key = manager.rows[0].entry.key.clone();
        let app_id = manager.rows[0].entry.app_id;
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut harness = Harness::builder()
            .with_size(egui::vec2(800.0, 560.0))
            .build_ui_state(
                move |ui, state: &mut (Manager, Thumbs)| {
                    crate::layout::configure(ui.ctx(), true);
                    ui.set_style(ui.ctx().global_style());
                    let worker = Worker::new(tx.clone(), ui.ctx().clone());
                    state
                        .0
                        .touch_details(ui, &key, app_id, true, &mut state.1, &worker);
                },
                (manager, Thumbs::new()),
            );
        harness.get_by_label("Remove shortcut").click();
        harness.run();
        assert_eq!(harness.state().0.pending(), 1);
        harness.get_by_label("Undo changes").click();
        harness.run();
        assert_eq!(harness.state().0.pending(), 0);
    }
}
