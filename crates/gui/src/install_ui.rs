//! Shows the optional AppImage installation prompt.

use eframe::egui;
use steamshelve_core::appimage::Installation;

pub enum Action {
    Install,
    Skip,
}

pub struct Install {
    pub installation: Installation,
    pub working: bool,
    pub error: Option<String>,
}

impl Install {
    pub fn new(installation: Installation) -> Self {
        Self {
            installation,
            working: false,
            error: None,
        }
    }

    pub fn ui(&mut self, ctx: &egui::Context) -> Option<Action> {
        let mut action = None;
        egui::Modal::new(egui::Id::unique("install-appimage")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 48.0).clamp(180.0, 480.0));
            ui.heading("Install SteamShelve?");
            ui.label("Adds an application menu entry and keeps this download.");
            ui.label(self.installation.image.display().to_string());
            ui.add_space(6.0);
            if self.working {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Installing…");
                });
            } else {
                if let Some(error) = &self.error {
                    ui.colored_label(
                        egui::Color32::LIGHT_RED,
                        format!("Install failed: {error}. Retry or skip."),
                    );
                }
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button(if self.error.is_some() {
                            "Retry"
                        } else {
                            "Install for this user"
                        })
                        .clicked()
                    {
                        self.working = true;
                        self.error = None;
                        action = Some(Action::Install);
                    }
                    if ui.button("Skip").clicked() {
                        action = Some(Action::Skip);
                    }
                });
            }
        });
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{Harness, kittest::Queryable};

    #[test]
    fn skip_does_not_start_installation() {
        let install = Install::new(Installation::in_data(
            "download.AppImage".into(),
            std::path::Path::new("/tmp/data"),
        ));
        let mut harness = Harness::new_ui_state(
            |ui, state: &mut (Install, Option<Action>)| {
                if let Some(action) = state.0.ui(ui.ctx()) {
                    state.1 = Some(action);
                }
            },
            (install, None),
        );
        harness.get_by_label("Skip").click();
        harness.run();
        assert!(matches!(harness.state().1, Some(Action::Skip)));
        assert!(!harness.state().0.working);
    }

    #[test]
    fn install_requires_a_click() {
        let install = Install::new(Installation::in_data(
            "download.AppImage".into(),
            std::path::Path::new("/tmp/data"),
        ));
        let mut harness = Harness::new_ui_state(
            |ui, state: &mut (Install, Option<Action>)| {
                if let Some(action) = state.0.ui(ui.ctx()) {
                    state.1 = Some(action);
                }
            },
            (install, None),
        );
        assert!(harness.state().1.is_none());
        harness.get_by_label("Install for this user").click();
        harness.run_steps(2);
        assert!(matches!(harness.state().1, Some(Action::Install)));
        assert!(harness.state().0.working);
    }

    #[test]
    #[ignore = "writes screenshots; needs STEAMSHELVE_LAYOUT_OUT"]
    fn layout_appimage_install() {
        let out = std::path::PathBuf::from(std::env::var_os("STEAMSHELVE_LAYOUT_OUT").unwrap());
        std::fs::create_dir_all(&out).unwrap();
        for width in [320.0, 700.0] {
            let install = Install::new(Installation::in_data(
                "download.AppImage".into(),
                std::path::Path::new("/home/deck/.local/share"),
            ));
            let mut harness = Harness::builder()
                .with_size(egui::vec2(width, 600.0))
                .build_ui_state(
                    |ui, install: &mut Install| {
                        install.ui(ui.ctx());
                    },
                    install,
                );
            harness.run();
            harness
                .render()
                .unwrap()
                .save(out.join(format!("appimage-install-{width}.png")))
                .unwrap();
        }
    }
}
