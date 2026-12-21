//! Setup transfer controls in Settings.

use eframe::egui;
use steamshelve_core::{cloud, config::Settings, transfer};

use crate::sync_ui::{GREEN, RED};

#[derive(Default)]
pub struct TransferDraft {
    importing: bool,
    password: String,
    confirm: String,
    package: Option<transfer::Package>,
    pub busy: bool,
    status: Option<Result<String, String>>,
    confirm_install: bool,
}

pub enum Action {
    Export(String),
    Open(String),
    Import(transfer::Package),
    InstallRclone,
}

pub enum Message {
    Exported(Result<Option<std::path::PathBuf>, String>),
    Opened(Result<Option<transfer::Package>, String>),
    Imported(Result<Settings, String>),
    Installed(Result<std::path::PathBuf, String>),
}

impl TransferDraft {
    pub fn ui(&mut self, ui: &mut egui::Ui, rclone: Option<&std::path::Path>) -> Option<Action> {
        let mut action = None;
        let mut content = |ui: &mut egui::Ui| {
            ui.add_enabled_ui(!self.busy, |ui| {
                ui.horizontal(|ui| {
                    let changed = ui
                        .selectable_value(&mut self.importing, false, "Export")
                        .changed()
                        | ui.selectable_value(&mut self.importing, true, "Import")
                            .changed();
                    if changed {
                        self.password.clear();
                        self.confirm.clear();
                        self.package = None;
                        self.status = None;
                        self.confirm_install = false;
                    }
                });
                if let Some(package) = &self.package {
                    if package.has_api_key() {
                        ui.label("SteamGridDB key included");
                    }
                    if let Some(kind) = package.account_kind() {
                        let label = cloud::REMOTE_TYPES
                            .iter()
                            .find(|(k, _)| *k == kind)
                            .map_or(kind, |(_, label)| label);
                        ui.label(format!(
                            "Account: {label} ({})",
                            package.account_name().unwrap_or_default()
                        ));
                    }
                    if let Some(folder) = package.cloud_folder() {
                        ui.label(format!("Cloud folder: {folder}"));
                    }
                    let ready = !package.needs_rclone() || cloud::find_rclone(rclone).is_some();
                    if !ready {
                        if self.confirm_install {
                            ui.label("Download rclone from rclone.org?");
                            ui.horizontal(|ui| {
                                if ui.button("Install").clicked() {
                                    self.confirm_install = false;
                                    action = Some(Action::InstallRclone);
                                }
                                if ui.button("Cancel").clicked() {
                                    self.confirm_install = false;
                                }
                            });
                        } else if ui.button("Install rclone…").clicked() {
                            self.confirm_install = true;
                        }
                    }
                    if package.needs_rclone() {
                        ui.label("Import creates a separate account. Save applies the settings.");
                        ui.colored_label(
                            egui::Color32::from_rgb(220, 140, 40),
                            "Other local users can see account credentials while importing.",
                        );
                    } else {
                        ui.label("Save applies the imported settings.");
                    }
                    if package.uses_local_folder() {
                        ui.label("Choose this device's local folder under Save sync.");
                    }
                    if ui.add_enabled(ready, egui::Button::new("Import")).clicked() {
                        action = Some(Action::Import(package.clone()));
                    }
                    if ui.button("Choose another file").clicked() {
                        self.package = None;
                        self.status = None;
                    }
                } else {
                    if !self.importing {
                        ui.label("Exports the saved key and cloud account. Save changes first.");
                    }
                    ui.horizontal(|ui| {
                        let label = ui.label("Password");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.password)
                                .password(true)
                                .desired_width(240.0),
                        )
                        .labelled_by(label.id);
                    });
                    if !self.importing {
                        ui.horizontal(|ui| {
                            let label = ui.label("Confirm password");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.confirm)
                                    .password(true)
                                    .desired_width(240.0),
                            )
                            .labelled_by(label.id);
                        });
                        ui.label(
                            "Use at least 8 characters. This file contains account credentials.",
                        );
                    }
                    let ready = if self.importing {
                        !self.password.is_empty()
                    } else {
                        self.password.chars().count() >= 8 && self.password == self.confirm
                    };
                    if ui
                        .add_enabled(
                            ready,
                            egui::Button::new(if self.importing {
                                "Open…"
                            } else {
                                "Export…"
                            }),
                        )
                        .clicked()
                    {
                        let password = self.password.clone();
                        action = Some(if self.importing {
                            Action::Open(password)
                        } else {
                            Action::Export(password)
                        });
                    }
                }
            });
            if self.busy {
                ui.spinner();
            }
            if let Some(status) = &self.status {
                match status {
                    Ok(text) => {
                        ui.colored_label(GREEN, text);
                    }
                    Err(text) => {
                        ui.colored_label(RED, text);
                    }
                }
            }
        };
        if crate::layout::touch(ui) {
            content(ui);
        } else {
            egui::CollapsingHeader::new("Transfer setup").show(ui, content);
        }
        if action.is_some() {
            self.busy = true;
            self.status = None;
        }
        action
    }

    pub fn finished(&mut self, message: Message) -> Option<Settings> {
        self.busy = false;
        let result = match message {
            Message::Exported(Ok(Some(path))) => {
                self.password.clear();
                self.confirm.clear();
                Some(Ok(format!("Exported to {}", path.display())))
            }
            Message::Opened(Ok(Some(package))) => {
                self.password.clear();
                self.confirm.clear();
                self.package = Some(package);
                None
            }
            Message::Imported(Ok(settings)) => {
                self.package = None;
                self.status = Some(Ok("Imported. Check Save sync, then Save.".into()));
                return Some(settings);
            }
            Message::Installed(Ok(_)) => Some(Ok("rclone installed".into())),
            Message::Exported(Ok(None)) | Message::Opened(Ok(None)) => None,
            Message::Exported(Err(err))
            | Message::Opened(Err(err))
            | Message::Imported(Err(err))
            | Message::Installed(Err(err)) => Some(Err(err)),
        };
        self.status = result;
        None
    }
}

pub fn run(action: Action, settings: Settings) -> Message {
    match action {
        Action::InstallRclone => Message::Installed(
            steamshelve_core::setup::install_dir()
                .ok_or_else(|| "No data folder found for this user.".to_owned())
                .and_then(|dir| {
                    steamshelve_core::setup::install_rclone(&dir)
                        .map(|(path, _)| path)
                        .map_err(|e| e.to_string())
                }),
        ),
        Action::Export(password) => Message::Exported((|| {
            let Some(path) = rfd::FileDialog::new()
                .add_filter("SteamShelve setup", &["age"])
                .set_file_name("steamshelve-setup.age")
                .save_file()
            else {
                return Ok(None);
            };
            transfer::export(&path, &password, &settings).map_err(|e| e.to_string())?;
            Ok(Some(path))
        })()),
        Action::Open(password) => Message::Opened((|| {
            let Some(path) = rfd::FileDialog::new()
                .add_filter("SteamShelve setup", &["age"])
                .pick_file()
            else {
                return Ok(None);
            };
            transfer::read(&path, &password)
                .map(Some)
                .map_err(|e| e.to_string())
        })()),
        Action::Import(package) => {
            Message::Imported(transfer::apply(&package, &settings).map_err(|e| e.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{Harness, kittest::Queryable};

    #[test]
    #[ignore = "writes screenshots; needs STEAMSHELVE_LAYOUT_OUT"]
    fn layout_transfer() {
        let out = std::path::PathBuf::from(std::env::var_os("STEAMSHELVE_LAYOUT_OUT").unwrap());
        std::fs::create_dir_all(&out).unwrap();
        for mode in ["export", "import", "review", "error"] {
            let mut draft = TransferDraft {
                importing: mode != "export",
                ..Default::default()
            };
            if mode == "review" {
                let settings = Settings {
                    api_key: Some("example-key".into()),
                    sync: steamshelve_core::config::SyncSettings {
                        store: Some(cloud::StoreKind::Folder),
                        cloud_folder: Some("SteamShelve".into()),
                        ..Default::default()
                    },
                    ..Default::default()
                };
                draft.package = Some(transfer::collect(&settings).unwrap());
            }
            if mode == "error" {
                draft.status = Some(Err(
                    "Cannot open the transfer. Check the password and file.".into(),
                ));
            }
            let mut harness = Harness::builder()
                .with_size(egui::vec2(600.0, 350.0))
                .build_ui_state(
                    |ui, draft: &mut TransferDraft| {
                        ui.set_width(560.0);
                        draft.ui(ui, None);
                    },
                    draft,
                );
            harness.get_by_label("Transfer setup").click();
            harness.run();
            harness.run_steps(3);
            harness
                .render()
                .unwrap()
                .save(out.join(format!("transfer-{mode}.png")))
                .unwrap();
        }
    }
}
