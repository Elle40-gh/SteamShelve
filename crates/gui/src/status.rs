//! The window the `run` wrapper shows while it syncs before and after a game. A job runs
//! on a worker thread and reports through a [`Status`]; the window runs on the main
//! thread, which must own every eframe event loop.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};

use crate::sync_ui::{GREEN, ORANGE};

/// How long a finished window stays open after a success. A problem stays until closed.
const CLOSE_AFTER_OK: Duration = Duration::from_millis(1500);

/// How long a check runs before the window opens to offer [`View::Checking`]'s Play now,
/// also when the window is set to show only problems.
const OFFER_SKIP_AFTER: Duration = Duration::from_secs(3);

fn launch_app_id(game: Option<u64>, app: Option<u32>) -> Option<u32> {
    game.map(|id| {
        if (id >> 24) & 0xff == 2 {
            (id >> 32) as u32
        } else {
            (id & 0xff_ffff) as u32
        }
    })
    .filter(|id| *id != 0)
    .or(app.filter(|id| *id != 0))
}

#[cfg(target_os = "linux")]
mod steam_x11 {
    use winit::platform::x11::EventLoopBuilderExtX11 as _;
    use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, PropMode};
    use x11rb::wrapper::ConnectionExt as _;

    pub fn configure(options: &mut eframe::NativeOptions, app_id: u32) {
        options.viewport = options
            .viewport
            .clone()
            .with_app_id(format!("steam_app_{app_id}"));
        options.event_loop_builder = Some(Box::new(|builder| {
            builder.with_x11();
        }));
    }

    pub fn identify(
        cc: &eframe::CreationContext<'_>,
        app_id: u32,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let window = match cc.window_handle()?.as_raw() {
            RawWindowHandle::Xlib(handle) => handle.window as u32,
            RawWindowHandle::Xcb(handle) => handle.window.get(),
            _ => return Err("expected an X11 status window".into()),
        };
        let (connection, _) = x11rb::connect(None)?;
        let property = connection.intern_atom(false, b"STEAM_GAME")?.reply()?.atom;
        connection
            .change_property32(
                PropMode::REPLACE,
                window,
                property,
                AtomEnum::CARDINAL,
                &[app_id],
            )?
            .check()?;
        connection.flush()?;
        Ok(())
    }
}

/// What the window shows.
#[derive(Debug, Clone)]
pub enum View {
    Working(String),
    /// Work the user can skip with Play now.
    Checking(String),
    Ask {
        text: String,
        detail: String,
        choices: Vec<String>,
    },
    Done {
        text: String,
        problem: bool,
    },
}

struct Shared {
    view: View,
    /// The answer to the current [`View::Ask`].
    answer: Option<usize>,
    /// Set when the user closed the window or it cannot open; questions then take their
    /// default answer.
    closed: bool,
    finished: bool,
    done_at: Option<Instant>,
    /// Set when the user pressed Play now.
    skipped: bool,
    /// When the current [`View::Checking`] began.
    checking_since: Option<Instant>,
}

/// Reports a job's progress to the window and asks the user questions. Shared between the
/// job's thread and the window.
#[derive(Clone)]
pub struct Status {
    shared: Arc<(Mutex<Shared>, Condvar)>,
}

impl Status {
    fn new() -> Self {
        Self {
            shared: Arc::new((
                Mutex::new(Shared {
                    view: View::Working(String::new()),
                    answer: None,
                    closed: false,
                    finished: false,
                    done_at: None,
                    skipped: false,
                    checking_since: None,
                }),
                Condvar::new(),
            )),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set(&self, view: View) {
        let mut shared = self.lock();
        shared.done_at = matches!(view, View::Done { .. }).then(Instant::now);
        shared.checking_since = matches!(view, View::Checking(_)).then(Instant::now);
        shared.view = view;
        self.shared.1.notify_all();
    }

    pub fn working(&self, text: impl Into<String>) {
        self.set(View::Working(text.into()));
    }

    /// Shows `text` with a Play now button; [`Status::skipped`] turns true when it is
    /// pressed.
    pub fn checking(&self, text: impl Into<String>) {
        self.set(View::Checking(text.into()));
    }

    pub fn skipped(&self) -> bool {
        self.lock().skipped
    }

    fn skip(&self) {
        self.lock().skipped = true;
        self.shared.1.notify_all();
    }

    pub fn done(&self, text: impl Into<String>, problem: bool) {
        self.set(View::Done {
            text: text.into(),
            problem,
        });
    }

    /// Shows a question and blocks until the user picks one of `choices`. Returns the
    /// index of the choice, or `default` when the window is closed.
    pub fn ask(&self, text: &str, detail: &str, choices: &[&str], default: usize) -> usize {
        let mut shared = self.lock();
        shared.answer = None;
        shared.done_at = None;
        shared.view = View::Ask {
            text: text.to_owned(),
            detail: detail.to_owned(),
            choices: choices.iter().map(|c| (*c).to_owned()).collect(),
        };
        self.shared.1.notify_all();
        loop {
            if let Some(answer) = shared.answer.take() {
                shared.view = View::Working(String::new());
                return answer;
            }
            if shared.closed {
                shared.view = View::Working(String::new());
                return default;
            }
            shared = self
                .shared
                .1
                .wait(shared)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    fn answer(&self, index: usize) {
        self.lock().answer = Some(index);
        self.shared.1.notify_all();
    }

    fn close(&self) {
        self.lock().closed = true;
        self.shared.1.notify_all();
    }
}

/// Runs `job` on a worker thread and returns its result. With `show`, a window for game
/// `name` shows the job's progress; without it, a window opens only for a question or a
/// problem. Must run on the main thread.
pub fn run<R: Send>(id: &str, name: &str, show: bool, job: impl FnOnce(&Status) -> R + Send) -> R {
    let status = Status::new();
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let result = job(&status);
            status.lock().finished = true;
            status.shared.1.notify_all();
            result
        });
        if show {
            open(id, name, &status, false);
        }
        let mut opened = show;
        loop {
            let mut shared = status.lock();
            let problem = matches!(shared.view, View::Done { problem: true, .. });
            if problem && !opened && !shared.closed {
                opened = true;
                drop(shared);
                open(id, name, &status, false);
                continue;
            }
            if shared.finished {
                break;
            }
            let asking = matches!(shared.view, View::Ask { .. }) && shared.answer.is_none();
            if asking && !shared.closed {
                drop(shared);
                open(id, name, &status, true);
                continue;
            }
            let slow = shared
                .checking_since
                .is_some_and(|t| t.elapsed() >= OFFER_SKIP_AFTER);
            if slow && !opened && !shared.closed && !shared.skipped {
                opened = true;
                drop(shared);
                open(id, name, &status, false);
                continue;
            }
            shared = status
                .shared
                .1
                .wait_timeout(shared, Duration::from_millis(200))
                .unwrap_or_else(|e| e.into_inner())
                .0;
            drop(shared);
        }
        worker.join().expect("status job panicked")
    })
}

/// Opens the window and returns when it closes. With `ask_only`, the window closes once
/// the current question is answered.
fn open(id: &str, name: &str, status: &Status, ask_only: bool) {
    let touch_layout = steamshelve_core::config::load_settings()
        .map(|s| s.touch_layout)
        .unwrap_or(false);
    let steam_app_id = launch_app_id(
        std::env::var("SteamGameId")
            .ok()
            .and_then(|id| id.parse().ok()),
        std::env::var("SteamAppId")
            .ok()
            .and_then(|id| id.parse().ok()),
    );
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("SteamShelve: {name}"))
            .with_app_id("steamshelve")
            .with_inner_size(if touch_layout {
                [720.0, 420.0]
            } else {
                [520.0, 240.0]
            })
            .with_resizable(touch_layout)
            .with_active(true)
            .with_always_on_top(),
        ..Default::default()
    };
    #[cfg(target_os = "linux")]
    let (options, x11_app_id) = {
        let mut options = options;
        // Winit cannot request focus for a native Wayland window.
        let app_id = steam_app_id.filter(|_| std::env::var_os("DISPLAY").is_some());
        if let Some(app_id) = app_id {
            steam_x11::configure(&mut options, app_id);
        }
        (options, app_id)
    };
    let app = StatusWindow {
        name: name.to_owned(),
        status: status.clone(),
        ask_only,
        touch_layout,
        closing: false,
        request_focus: steam_app_id.is_some(),
    };
    if let Err(err) = eframe::run_native(
        "SteamShelve status",
        options,
        Box::new(|_cc| {
            #[cfg(target_os = "linux")]
            if let Some(app_id) = x11_app_id
                && let Err(err) = steam_x11::identify(_cc, app_id)
            {
                crate::run::log(
                    steamshelve_core::sync_log::Level::Warning,
                    Some(id),
                    &format!("status window identification failed: {err}"),
                );
            }
            Ok(Box::new(app))
        }),
    ) {
        crate::run::log(
            steamshelve_core::sync_log::Level::Error,
            Some(id),
            &format!("status window failed: {err}"),
        );
        status.close();
    }
}

pub struct StatusWindow {
    pub touch_layout: bool,
    pub name: String,
    pub status: Status,
    pub ask_only: bool,
    /// Set once the window closes itself, so the close is not taken as the user's.
    closing: bool,
    request_focus: bool,
}

impl StatusWindow {
    fn should_close(&self) -> bool {
        let shared = self.status.lock();
        match &shared.view {
            View::Ask { .. } => shared.answer.is_some(),
            View::Done { problem, .. } => {
                !problem
                    && shared.finished
                    && shared
                        .done_at
                        .is_some_and(|t| t.elapsed() >= CLOSE_AFTER_OK)
            }
            View::Working(_) | View::Checking(_) => shared.finished || self.ask_only,
        }
    }

    #[cfg(test)]
    pub fn preview(name: &str, view: View) -> Self {
        let status = Status::new();
        status.set(view);
        Self {
            name: name.to_owned(),
            status,
            ask_only: false,
            touch_layout: false,
            closing: false,
            request_focus: false,
        }
    }
}

impl eframe::App for StatusWindow {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        crate::layout::steam_insets(input);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) && !self.closing {
            self.status.close();
            return;
        }
        if self.should_close() {
            self.closing = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if std::mem::take(&mut self.request_focus) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        crate::layout::configure(&ctx, self.touch_layout);
        ui.set_style(ctx.global_style());
        crate::layout::reserve_insets(ui);
        let (view, finished) = {
            let shared = self.status.lock();
            (shared.view.clone(), shared.finished)
        };

        egui::Panel::bottom("buttons").show(ui, |ui| {
            ui.spacing_mut().button_padding = egui::vec2(12.0, 6.0);
            ui.add_space(6.0);
            let mut buttons = |ui: &mut egui::Ui| match &view {
                View::Ask { choices, .. } => {
                    for (i, choice) in choices.iter().enumerate() {
                        if ui
                            .add_sized(
                                [
                                    if self.touch_layout {
                                        ui.available_width()
                                    } else {
                                        0.0
                                    },
                                    ui.spacing().interact_size.y,
                                ],
                                egui::Button::new(choice),
                            )
                            .clicked()
                        {
                            self.status.answer(i);
                        }
                    }
                }
                View::Checking(_) if !self.status.skipped() && ui.button("Play now").clicked() => {
                    self.status.skip();
                }
                View::Done { problem: true, .. } if finished && ui.button("Close").clicked() => {
                    self.closing = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                _ => {}
            };
            if self.touch_layout {
                ui.vertical(&mut buttons);
            } else {
                ui.horizontal_wrapped(&mut buttons);
            }
            ui.add_space(6.0);
        });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading(&self.name);
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .show(ui, |ui| match &view {
                    View::Working(text) | View::Checking(text) => {
                        ui.horizontal_top(|ui| {
                            ui.spinner();
                            ui.add(egui::Label::new(text).wrap());
                        });
                    }
                    View::Ask { text, detail, .. } => {
                        ui.label(text);
                        if !detail.is_empty() {
                            ui.label(RichText::new(detail).color(Color32::GRAY));
                        }
                    }
                    View::Done { text, problem } => {
                        let color = if *problem { ORANGE } else { GREEN };
                        ui.label(RichText::new(text).color(color));
                    }
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_game_id_takes_priority_over_steam_app_id() {
        let shortcut = 3_104_731_196_u32;
        let game = (u64::from(shortcut) << 32) | 0x0200_0000;
        assert_eq!(launch_app_id(Some(game), Some(0)), Some(shortcut));
        assert_eq!(launch_app_id(Some(440), Some(0)), Some(440));
        assert_eq!(launch_app_id(Some(0), Some(440)), Some(440));
        assert_eq!(launch_app_id(Some(0), Some(0)), None);
    }

    #[test]
    fn completed_status_can_close_without_painting() {
        let mut status = StatusWindow::preview(
            "Game",
            View::Done {
                text: "Synced".into(),
                problem: false,
            },
        );
        {
            let mut shared = status.status.lock();
            shared.finished = true;
            shared.done_at = Some(Instant::now() - CLOSE_AFTER_OK * 2);
        }
        let ctx = egui::Context::default();
        let input = egui::RawInput::default();
        let output = ctx.run_logic(&input, |ctx| {
            eframe::App::logic(&mut status, ctx, &mut eframe::Frame::_new_kittest());
        });
        assert!(
            output.viewport_commands[&egui::ViewportId::ROOT]
                .contains(&egui::ViewportCommand::Close)
        );
    }
}
