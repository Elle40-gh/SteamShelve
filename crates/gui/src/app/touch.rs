//! Shows the touch layout: Import rows, the Add, View and Tools dialogs, and game pages.

use super::*;
use crate::layout;

/// A touch dialog of the Import tab.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ImportSheet {
    Add,
    View,
    Tools,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PageTab {
    Details,
    Art,
    Saves,
}

/// The game shown full-window in the touch layout.
#[derive(Clone, PartialEq)]
pub(super) struct GamePage {
    pub target: Target,
    pub tab: PageTab,
}

impl SteamShelveApp {
    /// Opens the touch page of `target` on `tab`. Closes the Art and Saves panels of
    /// other games.
    pub(super) fn open_page(&mut self, target: Target, tab: PageTab) {
        if self.art_panel.as_ref().is_some_and(|p| p.target != target) {
            self.art_panel = None;
        }
        if let Target::Shortcut { key, app_id } = &target
            && self
                .saves_panel
                .as_ref()
                .is_some_and(|p| !p.is_for(key, *app_id))
        {
            self.saves_panel = None;
        }
        self.game_page = Some(GamePage { target, tab });
    }

    fn close_page(&mut self) {
        self.game_page = None;
        self.art_panel = None;
        self.saves_panel = None;
    }

    pub(super) fn touch_list(&mut self, ui: &mut egui::Ui) {
        let busy = self.busy();
        let groups = self.groups();
        let visible: Vec<usize> = groups.iter().flat_map(|g| g.rows.iter().copied()).collect();
        let total = self.rows.iter().filter(|r| !is_tool_row(r)).count();
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Search names…")
                    .desired_width((ui.available_width() - 560.0).clamp(140.0, 360.0)),
            );
            if ui
                .add_enabled(!busy, egui::Button::new("Add games…"))
                .clicked()
            {
                self.import_sheet = Some(ImportSheet::Add);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.selectable_value(&mut self.grid_view, true, "⊞ Grid");
                ui.selectable_value(&mut self.grid_view, false, "☰ List");
                if ui.button("Tools").clicked() {
                    self.import_sheet = Some(ImportSheet::Tools);
                }
                let view = if visible.len() == total {
                    "View · All".to_owned()
                } else {
                    format!("View · {} of {total}", visible.len())
                };
                if ui.button(view).clicked() {
                    self.import_sheet = Some(ImportSheet::View);
                }
            });
        });
        if self.scanning > 0 {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Scanning…");
            });
        }
        if self.rows.is_empty() {
            super::empty_import(ui);
        } else if self.grid_view {
            self.import_cards(ui);
        } else {
            self.import_rows(ui, groups, &visible);
        }
        self.import_sheet_ui(ui);
    }

    fn import_rows(&mut self, ui: &mut egui::Ui, groups: Vec<Group>, visible: &[usize]) {
        let busy = self.busy();
        let mut changed = false;
        let mut open = None;
        if self.group_by == GroupBy::None && !visible.is_empty() {
            ui.horizontal(|ui| {
                changed |= select_all_checkbox(ui, &mut self.rows, visible, busy);
                ui.label("Select all");
            });
        }
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                for group in groups {
                    if self.group_by != GroupBy::None {
                        ui.horizontal(|ui| {
                            changed |= select_all_checkbox(ui, &mut self.rows, &group.rows, busy);
                            let collapsed = self.collapsed.contains(&group.key);
                            let arrow = if collapsed { "⏵" } else { "⏷" };
                            let label = format!("{arrow} {} · {}", group.label, group.rows.len());
                            if ui
                                .add(egui::Button::new(RichText::new(label).strong()).frame(false))
                                .clicked()
                                && !self.collapsed.remove(&group.key)
                            {
                                self.collapsed.insert(group.key.clone());
                            }
                        });
                        if self.collapsed.contains(&group.key) {
                            continue;
                        }
                    }
                    for i in group.rows {
                        let has_key = self.has_api_key;
                        let row = &mut self.rows[i];
                        ui.push_id(row.key().to_path_buf(), |ui| {
                            ui.horizontal(|ui| {
                                ui.add_enabled_ui(!busy && row.can_check(), |ui| {
                                    let response = ui.checkbox(&mut row.checked, "");
                                    let name = format!("Select {}", row.name);
                                    let checked = row.checked;
                                    response.widget_info(|| {
                                        egui::WidgetInfo::selected(
                                            egui::Role::CheckBox,
                                            response.enabled(),
                                            checked,
                                            &name,
                                        )
                                    });
                                    if response.changed() {
                                        row.touched = true;
                                        changed = true;
                                    }
                                });
                                let response = layout::row(ui, &row.name, |ui| {
                                    if row.excluded {
                                        ui.multiply_opacity(0.5);
                                    }
                                    ui.vertical(|ui| {
                                        ui.set_width((ui.available_width() - 30.0).max(80.0));
                                        ui.add(
                                            egui::Label::new(RichText::new(&row.name).strong())
                                                .truncate()
                                                .selectable(false),
                                        );
                                        ui.add(
                                            egui::Label::new(import_meta(ui, row, has_key))
                                                .selectable(false),
                                        );
                                    });
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| ui.label(RichText::new("›").color(Color32::GRAY)),
                                    );
                                });
                                if response.clicked() {
                                    open = Some(row.key().to_path_buf());
                                }
                            });
                            ui.separator();
                        });
                    }
                }
                if visible.is_empty() {
                    ui.label("No games match the search and filters.");
                }
            });
        if let Some(key) = open {
            self.open_page(Target::Import(key), PageTab::Details);
        }
        if changed {
            self.refresh_statuses();
        }
    }

    fn import_sheet_ui(&mut self, ui: &mut egui::Ui) {
        let Some(sheet) = self.import_sheet else {
            return;
        };
        let ctx = ui.ctx().clone();
        let mut close = false;
        let closed = match sheet {
            ImportSheet::Add => layout::sheet(&ctx, "Add games", |ui| close = self.add_sheet(ui)),
            ImportSheet::View => layout::sheet(&ctx, "View", |ui| self.view_sheet(ui)),
            ImportSheet::Tools => layout::sheet(&ctx, "Tools", |ui| close = self.tools_sheet(ui)),
        };
        if closed || close {
            self.import_sheet = None;
        }
    }

    /// Shows the ways to add games and the scanned folders. Returns true when a picked
    /// action closes the dialog.
    fn add_sheet(&mut self, ui: &mut egui::Ui) -> bool {
        let scanning = self.scanning > 0;
        let scan_note = if scanning { "A scan is running" } else { "" };
        if layout::sheet_item(ui, !scanning, "Find games…", scan_note).clicked() {
            self.discovery = Some(crate::discovery_ui::Discovery::open(&self.worker));
            return true;
        }
        if layout::sheet_item(ui, true, "Add folders…", "").clicked() {
            self.pick_folders();
            return true;
        }
        if layout::sheet_item(ui, true, "Add executables…", "").clicked() {
            self.pick_files();
            return true;
        }
        layout::section(ui, "Scanned folders");
        if self.settings.scan_folders.is_empty() {
            ui.label("None");
        }
        let mut remove = None;
        for (i, folder) in self.settings.scan_folders.iter().enumerate() {
            // Lays out Remove first so a long path truncates into the space left.
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let button = ui.button(RichText::new("Remove").color(RED));
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let path = egui::Label::new(folder.display().to_string()).truncate();
                        let label = ui.add(path);
                        if button.labelled_by(label.id).clicked() {
                            remove = Some(i);
                        }
                    });
                });
            });
        }
        if let Some(i) = remove {
            let folder = self.settings.scan_folders.remove(i);
            self.rows.retain(|r| r.folder.as_ref() != Some(&folder));
            self.save_settings();
            self.refresh_statuses();
        }
        if layout::sheet_item(ui, !scanning, "Refresh", "Scans folders and reloads Steam").clicked()
        {
            self.reload_and_report();
            for folder in self.settings.scan_folders.clone() {
                self.start_scan(folder);
            }
            return true;
        }
        false
    }

    fn view_sheet(&mut self, ui: &mut egui::Ui) {
        let mut counts = [0usize; 4];
        for row in self.rows.iter().filter(|r| !is_tool_row(r) && !r.excluded) {
            counts[Category::of(&row.status).index()] += 1;
        }
        let excluded = self
            .rows
            .iter()
            .filter(|r| !is_tool_row(r) && r.excluded)
            .count();
        layout::section(ui, "Show");
        ui.horizontal_wrapped(|ui| {
            for category in Category::ALL {
                let text = format!("{} {}", category.label(), counts[category.index()]);
                ui.toggle_value(&mut self.shown[category.index()], text);
            }
            ui.toggle_value(&mut self.show_excluded, format!("Excluded {excluded}"));
        });
        layout::section(ui, "Group by");
        ui.horizontal_wrapped(|ui| {
            for group_by in [GroupBy::Status, GroupBy::Folder, GroupBy::None] {
                ui.selectable_value(&mut self.group_by, group_by, group_by.label());
            }
        });
        layout::section(ui, "Sort by");
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.sort_key, SortKey::Name, "Name");
            ui.selectable_value(&mut self.sort_key, SortKey::Status, "Status");
            ui.checkbox(&mut self.sort_ascending, "Ascending");
        });
    }

    /// Shows the name tools. Returns true when a picked tool closes the dialog.
    fn tools_sheet(&mut self, ui: &mut egui::Ui) -> bool {
        let busy = self.busy();
        let note = match self.checking {
            _ if !self.has_api_key => "Set a SteamGridDB API key in Settings".to_owned(),
            Some((done, total)) => format!("Checking {done}/{total}"),
            None if busy => "An import is running".to_owned(),
            None => "Shows SteamGridDB titles that differ".to_owned(),
        };
        if layout::sheet_item(
            ui,
            self.has_api_key && !busy && self.checking.is_none(),
            "Check names",
            &note,
        )
        .clicked()
        {
            self.check_names();
            return true;
        }
        let suggestions = self.suggestion_count();
        if layout::sheet_item(
            ui,
            suggestions > 0 && !busy,
            format!("Use all suggestions ({suggestions})"),
            "",
        )
        .clicked()
        {
            self.use_all_suggestions();
            return true;
        }
        false
    }

    /// Shows the import summary, the reason importing is blocked, and the import button
    /// on the right.
    pub(super) fn touch_footer(&mut self, ui: &mut egui::Ui) {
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
        let reason = match () {
            _ if selected == 0 || can_import => None,
            _ if pending_edits => Some("Save or discard the changes in Shortcuts first"),
            _ => self.write_block(),
        };
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if let ImportState::Running(text) = &self.import {
                ui.spinner();
                ui.label(text);
            } else {
                ui.label(format!("{selected} selected · {importable} new"));
                if !self.has_api_key {
                    ui.colored_label(ORANGE, "· Art off");
                }
            }
            if let Some(reason) = reason {
                ui.colored_label(ORANGE, reason);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(AfterClose::Import) = self.after_close {
                    if ui.button("Cancel").clicked() {
                        self.after_close = None;
                    }
                    ui.label("Importing when Steam has closed");
                    ui.spinner();
                    return;
                }
                let label = if close_first {
                    format!("Close Steam and import {selected}")
                } else {
                    format!("Import {selected}")
                };
                if ui
                    .add_enabled(can_import, egui::Button::new(RichText::new(label).strong()))
                    .clicked()
                {
                    if close_first {
                        self.close_steam_then(AfterClose::Import);
                    } else {
                        self.start_import();
                    }
                }
            });
        });
        ui.add_space(6.0);
    }

    /// Shows the open game page with its header, tab and footer. Returns the Shortcuts
    /// action it asks for.
    pub(super) fn game_page_ui(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let page = self.game_page.clone()?;
        let (name, can_art) = match &page.target {
            Target::Import(key) => match self.rows.iter().find(|r| r.key() == key) {
                Some(row) => (row.name.trim().to_owned(), row.can_check()),
                None => {
                    self.close_page();
                    return None;
                }
            },
            Target::Shortcut { key, app_id } => match self.manager.row_info(key, *app_id) {
                Some((name, _)) => (name, true),
                None => {
                    self.close_page();
                    return None;
                }
            },
        };
        let shortcut = matches!(page.target, Target::Shortcut { .. });
        let mut tab = page.tab;
        if (tab == PageTab::Art && !can_art) || (tab == PageTab::Saves && !shortcut) {
            tab = PageTab::Details;
        }
        self.sync_page_panels(&page.target, tab);
        let mut back = false;
        egui::Panel::top("page-header").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let label = if shortcut {
                    "‹ Shortcuts"
                } else {
                    "‹ Import"
                };
                back = ui.button(label).clicked();
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if shortcut {
                        ui.selectable_value(&mut tab, PageTab::Saves, "Saves");
                    }
                    if can_art {
                        ui.selectable_value(&mut tab, PageTab::Art, "Art");
                    }
                    ui.selectable_value(&mut tab, PageTab::Details, "Details");
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(RichText::new(&name).heading()).truncate());
                    });
                });
            });
            ui.add_space(4.0);
        });
        if shortcut {
            egui::Panel::bottom("manager-footer").show(ui, |ui| self.shortcut_footer(ui));
        } else {
            egui::Panel::bottom("footer").show(ui, |ui| self.footer(ui));
        }
        let mut action = None;
        let (mut art_action, mut saves_action) = (None, None);
        let steam_root = self
            .steam
            .as_ref()
            .map(|s| s.root.path.clone())
            .unwrap_or_default();
        egui::CentralPanel::default().show(ui, |ui| match (&page.target, tab) {
            (Target::Import(key), PageTab::Details) => self.import_details(ui, key),
            (Target::Shortcut { key, app_id }, PageTab::Details) => {
                let editable = self.shortcuts_editable();
                action = self.manager.touch_details(
                    ui,
                    key,
                    *app_id,
                    editable,
                    &mut self.thumbs,
                    &self.worker,
                );
            }
            (target, PageTab::Art) => {
                let detail = match target {
                    Target::Import(key) => self
                        .rows
                        .iter()
                        .find(|r| r.key() == key)
                        .map(|r| r.exe.display().to_string()),
                    Target::Shortcut { key, app_id } => {
                        self.manager.row_info(key, *app_id).map(|(_, exe)| exe)
                    }
                }
                .unwrap_or_default();
                if let Some(panel) = &mut self.art_panel {
                    art_action = panel.ui(
                        ui,
                        &name,
                        &detail,
                        &mut self.thumbs,
                        self.source.as_ref(),
                        &self.worker,
                    );
                }
            }
            (Target::Shortcut { key, app_id }, PageTab::Saves) => {
                if let (Some(panel), Some(info)) = (
                    &mut self.saves_panel,
                    self.manager.shortcut_info(key, *app_id),
                ) {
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
            (Target::Import(_), PageTab::Saves) => {}
        });
        if let Some(page) = &mut self.game_page {
            page.tab = tab;
        }
        if let Some(a) = saves_action {
            self.handle_saves(a);
        }
        self.finish_art_panel(art_action);
        if back {
            self.close_page();
        }
        action
    }

    /// Opens the Art or Saves panel that the page's tab shows.
    fn sync_page_panels(&mut self, target: &Target, tab: PageTab) {
        match (tab, target) {
            (PageTab::Art, _) if self.art_panel.as_ref().is_some_and(|p| p.target == *target) => {}
            (PageTab::Art, Target::Import(key)) => {
                if let Some(i) = self.rows.iter().position(|r| r.key() == key) {
                    self.art_panel = None;
                    self.toggle_import_art(i);
                }
            }
            (PageTab::Art, Target::Shortcut { .. }) => self.open_shortcut_art(target.clone()),
            (PageTab::Saves, Target::Shortcut { key, app_id })
                if !self
                    .saves_panel
                    .as_ref()
                    .is_some_and(|p| p.is_for(key, *app_id)) =>
            {
                self.saves_panel = Some(SavesPanel::new(key.clone(), *app_id));
            }
            _ => {}
        }
    }

    /// Shows the Details page of the Import row `key`.
    fn import_details(&mut self, ui: &mut egui::Ui, key: &Path) {
        let Some(i) = self.rows.iter().position(|r| r.key() == key) else {
            return;
        };
        let busy = self.busy();
        let mut changed = false;
        let mut exclude = false;
        let mut remove = false;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                let row = &mut self.rows[i];
                let (text, color) = if row.excluded {
                    ("Excluded".into(), Color32::GRAY)
                } else {
                    status_text(&row.status)
                };
                ui.colored_label(color, text);
                for warning in &row.warnings {
                    ui.colored_label(ORANGE, warning_text(warning));
                }
                ui.add_enabled_ui(!busy && row.can_check(), |ui| {
                    if ui.checkbox(&mut row.checked, "Import this game").changed() {
                        row.touched = true;
                        changed = true;
                    }
                });
                ui.add_enabled_ui(!busy && !row.excluded, |ui| {
                    layout::section(ui, "Shortcut");
                    let label = ui.label("Name");
                    let response = ui
                        .add(
                            egui::TextEdit::singleline(&mut row.name)
                                .desired_width(ui.available_width()),
                        )
                        .labelled_by(label.id);
                    changed |= response.changed();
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
                        changed = true;
                    }
                    ui.label("Executable");
                    exe_cell(ui, row, busy, ui.available_width(), &mut changed);
                    ui.add(
                        egui::Label::new(RichText::new(row.exe.display().to_string()).small())
                            .wrap(),
                    );
                });
                layout::section(ui, "List");
                ui.horizontal_wrapped(|ui| {
                    exclude = exclusion_button(ui, row, busy).clicked();
                    remove = row.folder.is_none()
                        && ui
                            .add_enabled(!busy, egui::Button::new("Remove from list"))
                            .clicked();
                });
                if row.exes.is_empty() {
                    ui.label("No executable was found for this game.");
                } else if busy {
                    ui.colored_label(ORANGE, "An import is running.");
                }
            });
        if exclude {
            self.toggle_excluded(i);
        }
        if remove {
            self.rows.remove(i);
            self.close_page();
            changed = true;
        }
        if changed {
            self.refresh_statuses();
        }
    }
}

/// Returns the status, executable, art and warnings of an Import row on one line.
fn import_meta(ui: &egui::Ui, row: &Row, has_key: bool) -> egui::text::LayoutJob {
    let (status, color) = if row.excluded {
        ("Excluded".into(), Color32::GRAY)
    } else {
        status_text(&row.status)
    };
    let mut job = egui::text::LayoutJob::default();
    let font = egui::TextStyle::Small.resolve(ui.style());
    let mut add = |text: &str, color: Color32| {
        job.append(text, 0.0, egui::TextFormat::simple(font.clone(), color));
    };
    add(&status, color);
    if !row.exes.is_empty() {
        add(&format!(" · {}", row.exe_label(&row.exe)), Color32::GRAY);
    }
    if row.can_check() {
        let art = match &row.art {
            _ if !has_key => "off".to_owned(),
            Some(choice) => format!("{}/{}", choice.images.len(), ArtKind::ALL.len()),
            None => "auto".to_owned(),
        };
        add(&format!(" · Art: {art}"), Color32::GRAY);
    }
    match row.warnings.len() {
        0 => {}
        1 => add(&format!(" · {}", warning_text(&row.warnings[0])), ORANGE),
        n => add(&format!(" · {n} warnings"), ORANGE),
    }
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.max_width = ui.available_width();
    job
}
