//! The art side panel: picks the SteamGridDB match and the image of each art slot for one
//! game, with thumbnails.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use eframe::egui::{self, Color32, RichText, Sense, Vec2};
use steamshelve_core::art::{self, ArtChoice, ArtGame, ArtImage, ArtKind, ArtSource, SteamGridDb};

use crate::worker::{Msg, Worker};

const ORANGE: Color32 = Color32::from_rgb(230, 150, 60);
const RED: Color32 = Color32::from_rgb(220, 90, 90);
/// Thumbnail downloads running at once.
const MAX_DOWNLOADS: usize = 8;

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

/// Returns a request ID no earlier request used.
fn next_request() -> u64 {
    NEXT_REQUEST.fetch_add(1, Ordering::Relaxed)
}

/// The game the panel picks art for.
#[derive(Clone, PartialEq, Eq)]
pub enum Target {
    /// A row of the Import tab, by its row key.
    Import(PathBuf),
    /// An existing shortcut.
    Shortcut { key: String, app_id: u32 },
}

enum Load<T> {
    Loading,
    Ready(T),
    Failed(String),
}

/// Longest side of a decoded image, in pixels. Larger images are scaled down: GPU
/// textures are limited to 8192 pixels per side, and wgpu panics above the limit. The
/// grid view holds one texture per card, so the limit also bounds GPU memory.
const MAX_SIDE: u32 = 640;

/// Decodes `bytes` into an image no larger than [`MAX_SIDE`] on either side.
fn decode(bytes: &[u8]) -> Result<egui::ColorImage, String> {
    let image = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
    let image = if image.width().max(image.height()) > MAX_SIDE {
        image.thumbnail(MAX_SIDE, MAX_SIDE)
    } else {
        image
    };
    let size = [image.width() as usize, image.height() as usize];
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        size,
        image.to_rgba8().as_raw(),
    ))
}

/// Returns the [`Thumbs`] key of a file in `grid/`.
pub fn file_key(path: &Path) -> String {
    format!("file://{}", path.display())
}

/// Decoded thumbnails by URL, and slot files by [`file_key`], shared by every panel.
pub struct Thumbs {
    images: HashMap<String, Load<egui::TextureHandle>>,
    running: usize,
}

impl Thumbs {
    pub fn new() -> Self {
        Self {
            images: HashMap::new(),
            running: 0,
        }
    }

    /// Stores the decoded image for `key` as a texture.
    pub fn loaded(
        &mut self,
        ctx: &egui::Context,
        key: String,
        result: Result<egui::ColorImage, String>,
    ) {
        self.running = self.running.saturating_sub(1);
        let entry = match result {
            Ok(image) => Load::Ready(ctx.load_texture(&key, image, egui::TextureOptions::LINEAR)),
            Err(err) => Load::Failed(err),
        };
        self.images.insert(key, entry);
    }

    /// Drops the image for `key`, so it loads again when shown.
    pub fn forget(&mut self, key: &str) {
        self.images.remove(key);
    }

    /// Shows the image for `key` inside a `size` box. Starts `read` on a background
    /// thread to get its bytes when the image is not loaded yet and the box is on screen.
    fn show(
        &mut self,
        ui: &mut egui::Ui,
        worker: &Worker,
        key: &str,
        size: Vec2,
        read: impl FnOnce() -> Result<Vec<u8>, String> + Send + 'static,
    ) -> egui::Response {
        let (rect, response) = frame(ui, size);
        match self.images.get(key) {
            Some(Load::Ready(texture)) => {
                let image =
                    egui::Image::from_texture(egui::load::SizedTexture::from_handle(texture))
                        .fit_to_exact_size(size);
                ui.put(rect, image);
                response
            }
            Some(Load::Failed(err)) => {
                ui.put(rect, egui::Label::new(RichText::new("⚠").color(RED)));
                response.on_hover_text(format!("Cannot show the image: {err}"))
            }
            Some(Load::Loading) => {
                spinner(ui, rect);
                response
            }
            None => {
                if self.running < MAX_DOWNLOADS && ui.is_rect_visible(rect) {
                    self.running += 1;
                    self.images.insert(key.to_owned(), Load::Loading);
                    let key = key.to_owned();
                    worker.spawn(move |_| {
                        let result = read().and_then(|bytes| decode(&bytes));
                        Some(Msg::Thumb { key, result })
                    });
                }
                spinner(ui, rect);
                response
            }
        }
    }

    /// Shows the image at `url`, downloading it first.
    pub fn show_url(
        &mut self,
        ui: &mut egui::Ui,
        source: &Arc<SteamGridDb>,
        worker: &Worker,
        url: &str,
        size: Vec2,
    ) -> egui::Response {
        let (source, owned) = (Arc::clone(source), url.to_owned());
        self.show(ui, worker, url, size, move || {
            source.download(&owned).map_err(|e| e.to_string())
        })
    }

    /// Shows the image file at `path`.
    pub fn show_file(
        &mut self,
        ui: &mut egui::Ui,
        worker: &Worker,
        path: &Path,
        size: Vec2,
    ) -> egui::Response {
        let owned = path.to_path_buf();
        self.show(ui, worker, &file_key(path), size, move || {
            std::fs::read(&owned).map_err(|e| e.to_string())
        })
    }
}

fn spinner(ui: &egui::Ui, rect: egui::Rect) {
    egui::Spinner::new().paint_at(ui, rect.shrink(rect.height().min(rect.width()) / 3.0));
}

/// Allocates a clickable `size` box with a dark background.
pub fn frame(ui: &mut egui::Ui, size: Vec2) -> (egui::Rect, egui::Response) {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    ui.painter()
        .rect_filled(rect, 3.0, ui.visuals().extreme_bg_color);
    (rect, response)
}

/// Work the app performs for the panel.
pub enum PanelAction {
    Close,
    /// Put these images into the shortcut's slots.
    Apply(Vec<(ArtKind, ArtImage)>),
}

pub struct ArtPanel {
    pub target: Target,
    search: String,
    /// Replies to older searches and image lists are dropped.
    search_request: u64,
    images_request: u64,
    matches: Load<Vec<ArtGame>>,
    game: Option<ArtGame>,
    /// Images per slot, indexed by [`ArtKind::index`].
    lists: [Load<Vec<ArtImage>>; 5],
    /// Picked image per slot; `None` keeps the slot's current file.
    picked: [Option<usize>; 5],
    /// Files in the slots of an existing shortcut.
    current: [Option<PathBuf>; 5],
    /// The slot whose thumbnails are listed.
    picker: Option<ArtKind>,
    /// Picks to restore when the lists of its game arrive.
    initial: Option<ArtChoice>,
    /// True once the user changed the match: every slot then starts at the first image,
    /// also slots that hold a file.
    rematched: bool,
    pub applying: bool,
    /// The outcome of the last Apply.
    pub result: Option<String>,
}

impl ArtPanel {
    /// Opens the panel for `target` and searches `name`. `initial` restores earlier
    /// picks; `current` holds the files in the target's slots.
    pub fn open(
        target: Target,
        name: &str,
        initial: Option<ArtChoice>,
        current: [Option<PathBuf>; 5],
        source: Option<&Arc<SteamGridDb>>,
        worker: &Worker,
    ) -> Self {
        let mut panel = Self {
            target,
            search: name.trim().to_owned(),
            search_request: 0,
            images_request: 0,
            matches: Load::Loading,
            game: None,
            lists: std::array::from_fn(|_| Load::Loading),
            picked: [None; 5],
            current,
            picker: None,
            initial,
            rematched: false,
            applying: false,
            result: None,
        };
        if let Some(source) = source {
            if let Some(game) = panel.initial.as_ref().map(|c| c.game.clone()) {
                panel.select_game(game, source, worker);
            }
            panel.start_search(source, worker);
        }
        panel
    }

    fn start_search(&mut self, source: &Arc<SteamGridDb>, worker: &Worker) {
        let request = next_request();
        self.search_request = request;
        self.matches = Load::Loading;
        let (source, term) = (Arc::clone(source), self.search.trim().to_owned());
        worker.spawn(move |_| {
            let result = art::matches(&*source, &term).map_err(|e| e.to_string());
            Some(Msg::ArtMatches { request, result })
        });
    }

    fn select_game(&mut self, game: ArtGame, source: &Arc<SteamGridDb>, worker: &Worker) {
        let request = next_request();
        self.images_request = request;
        self.lists = std::array::from_fn(|_| Load::Loading);
        self.picked = [None; 5];
        self.picker = None;
        for kind in ArtKind::ALL {
            let (source, id) = (Arc::clone(source), game.id);
            worker.spawn(move |_| {
                let result = source.images(id, kind).map_err(|e| e.to_string());
                Some(Msg::ArtImages {
                    request,
                    kind,
                    result,
                })
            });
        }
        self.game = Some(game);
    }

    /// Stores the matches of search `request`. Selects the first match when no game is
    /// selected.
    pub fn matches_found(
        &mut self,
        request: u64,
        result: Result<Vec<ArtGame>, String>,
        source: Option<&Arc<SteamGridDb>>,
        worker: &Worker,
    ) {
        if request != self.search_request {
            return;
        }
        match result {
            Ok(games) => {
                if self.game.is_none()
                    && let (Some(first), Some(source)) = (games.first(), source)
                {
                    self.select_game(first.clone(), source, worker);
                }
                self.matches = Load::Ready(games);
            }
            Err(err) => self.matches = Load::Failed(err),
        }
    }

    /// Stores the `kind` images of list `request` and picks the restored image, else the
    /// first image when the slot is empty.
    pub fn images_found(
        &mut self,
        request: u64,
        kind: ArtKind,
        result: Result<Vec<ArtImage>, String>,
    ) {
        if request != self.images_request {
            return;
        }
        let k = kind.index();
        self.lists[k] = match result {
            Ok(images) => {
                let restored = self
                    .initial
                    .as_ref()
                    .filter(|c| Some(&c.game) == self.game.as_ref())
                    .and_then(|c| c.image(kind))
                    .and_then(|chosen| images.iter().position(|i| i.url == chosen.url));
                let replace = self.current[k].is_none() || self.rematched;
                self.picked[k] = restored.or_else(|| (replace && !images.is_empty()).then_some(0));
                Load::Ready(images)
            }
            Err(err) => Load::Failed(err),
        };
    }

    /// Returns the picks for an import, once every list has loaded.
    pub fn choice(&self) -> Option<ArtChoice> {
        let game = self.game.clone()?;
        if self.lists.iter().any(|l| matches!(l, Load::Loading)) {
            return None;
        }
        Some(ArtChoice {
            game,
            images: self.picks(),
        })
    }

    /// Returns the picked image of each slot that does not keep its current file.
    fn picks(&self) -> Vec<(ArtKind, ArtImage)> {
        ArtKind::ALL
            .into_iter()
            .filter_map(|kind| {
                let i = self.picked[kind.index()]?;
                match &self.lists[kind.index()] {
                    Load::Ready(list) => list.get(i).map(|image| (kind, image.clone())),
                    _ => None,
                }
            })
            .collect()
    }

    /// Records that Apply finished, with the shortcut's slot files now in `current`.
    /// Slots that have a file again show it.
    pub fn applied(&mut self, current: [Option<PathBuf>; 5], result: String) {
        self.applying = false;
        self.result = Some(result);
        for (k, file) in current.iter().enumerate() {
            if file.is_some() {
                self.picked[k] = None;
            }
        }
        self.current = current;
    }

    /// Returns the slot files of the shortcut, for refreshing their cached images.
    pub fn current_files(&self) -> impl Iterator<Item = &PathBuf> {
        self.current.iter().flatten()
    }

    /// Shows the panel for the game `name` at `detail`. Without `source` (no API key) it
    /// only explains that.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        name: &str,
        detail: &str,
        thumbs: &mut Thumbs,
        source: Option<&Arc<SteamGridDb>>,
        worker: &Worker,
    ) -> Option<PanelAction> {
        let mut action = None;
        ui.add_space(6.0);
        // The touch page shows the name and Back.
        if !crate::layout::touch(ui) {
            ui.horizontal(|ui| {
                ui.heading(name);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if crate::table::cross_button(ui, true)
                        .on_hover_text("Close")
                        .clicked()
                    {
                        action = Some(PanelAction::Close);
                    }
                });
            });
            ui.label(RichText::new(detail).small().color(Color32::GRAY));
        }
        let Some(source) = source else {
            ui.add_space(8.0);
            ui.label("Set a SteamGridDB API key in Settings to choose art.");
            return action;
        };

        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                section(ui, "SteamGridDB match");
                self.match_ui(ui, source, worker);
                section(ui, "Art");
                self.slots_ui(ui, thumbs, source, worker);
                if let Some(kind) = self.picker {
                    section(ui, &format!("Choose {}", kind.label()));
                    self.picker_ui(ui, kind, thumbs, source, worker);
                }
                ui.add_space(8.0);
                if let Target::Shortcut { .. } = self.target {
                    if let Some(a) = self.apply_ui(ui) {
                        action = Some(a);
                    }
                } else {
                    ui.label(
                        RichText::new("The import downloads the art shown here.")
                            .small()
                            .color(Color32::GRAY),
                    );
                }
            });
        action
    }

    fn match_ui(&mut self, ui: &mut egui::Ui, source: &Arc<SteamGridDb>, worker: &Worker) {
        let mut picked = None;
        ui.horizontal(|ui| {
            let selected = self
                .game
                .as_ref()
                .map_or_else(|| "No match".to_owned(), game_label);
            egui::ComboBox::from_id_salt("art-match")
                .selected_text(selected)
                .width(ui.available_width() - if crate::layout::touch(ui) { 64.0 } else { 30.0 })
                .show_ui(ui, |ui| match &self.matches {
                    Load::Ready(games) => {
                        for game in games {
                            let on = self.game.as_ref().is_some_and(|g| g.id == game.id);
                            if ui.selectable_label(on, game_label(game)).clicked() && !on {
                                picked = Some(game.clone());
                            }
                        }
                    }
                    Load::Loading => {
                        ui.spinner();
                    }
                    Load::Failed(err) => {
                        ui.colored_label(RED, err);
                    }
                });
            match &self.matches {
                Load::Loading => {
                    ui.spinner();
                }
                Load::Failed(err) => {
                    ui.label(RichText::new("⚠").color(RED))
                        .on_hover_text(format!("Search failed: {err}"));
                }
                Load::Ready(games) if games.is_empty() => {
                    ui.label(RichText::new("⚠").color(ORANGE))
                        .on_hover_text("No SteamGridDB match. Search for another name.");
                }
                Load::Ready(_) => {}
            }
        });
        let mut search = false;
        ui.horizontal(|ui| {
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Search SteamGridDB…")
                    .desired_width(ui.available_width() - 70.0),
            );
            search = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            search |= ui.button("Search").clicked();
        });
        if search && !self.search.trim().is_empty() {
            self.game = None;
            self.lists = std::array::from_fn(|_| Load::Loading);
            self.picked = [None; 5];
            self.picker = None;
            self.initial = None;
            self.rematched = true;
            self.start_search(source, worker);
        }
        if let Some(game) = picked {
            self.initial = None;
            self.rematched = true;
            self.select_game(game, source, worker);
        }
    }

    fn slots_ui(
        &mut self,
        ui: &mut egui::Ui,
        thumbs: &mut Thumbs,
        source: &Arc<SteamGridDb>,
        worker: &Worker,
    ) {
        let width = ui.available_width();
        let half = (width - ui.spacing().item_spacing.x) / 2.0;
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(half);
                let size = Vec2::new(half, (half * 1.5).min(270.0));
                self.slot_ui(ui, ArtKind::Portrait, size, thumbs, source, worker);
            });
            ui.vertical(|ui| {
                ui.set_width(half);
                let size = Vec2::new(half, half * 430.0 / 920.0);
                self.slot_ui(ui, ArtKind::Wide, size, thumbs, source, worker);
                ui.add_space(8.0);
                self.slot_ui(ui, ArtKind::Icon, Vec2::splat(64.0), thumbs, source, worker);
            });
        });
        ui.add_space(8.0);
        let size = Vec2::new(width, width * 620.0 / 1920.0);
        self.slot_ui(ui, ArtKind::Hero, size, thumbs, source, worker);
        ui.add_space(8.0);
        let size = Vec2::new(width, width * 0.3);
        self.slot_ui(ui, ArtKind::Logo, size, thumbs, source, worker);
    }

    /// Shows one slot: title and position, the picked or current image, and the step and
    /// Choose buttons.
    fn slot_ui(
        &mut self,
        ui: &mut egui::Ui,
        kind: ArtKind,
        size: Vec2,
        thumbs: &mut Thumbs,
        source: &Arc<SteamGridDb>,
        worker: &Worker,
    ) {
        let k = kind.index();
        let len = match &self.lists[k] {
            Load::Ready(list) => list.len(),
            _ => 0,
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(slot_title(kind)).small().color(Color32::GRAY));
            ui.with_layout(
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| match (&self.lists[k], self.picked[k]) {
                    (Load::Loading, _) if self.game.is_some() => {
                        ui.spinner();
                    }
                    (Load::Failed(err), _) => {
                        ui.label(RichText::new("⚠").color(RED))
                            .on_hover_text(format!("Listing images failed: {err}"));
                    }
                    (_, Some(i)) => {
                        ui.label(RichText::new(format!("{} / {len}", i + 1)).small());
                    }
                    (_, None) if self.current[k].is_some() => {
                        ui.label(RichText::new("current").small())
                            .on_hover_text("Current art is kept");
                    }
                    (Load::Ready(_), None) => {
                        ui.label(RichText::new("none on SteamGridDB").small().color(ORANGE));
                    }
                    _ => {}
                },
            );
        });

        let clicked = match (self.picked[k], &self.lists[k], &self.current[k]) {
            (Some(i), Load::Ready(list), _) if i < len => {
                let image = &list[i];
                let url = image.thumb.as_deref().unwrap_or(&image.url);
                let mut response = thumbs.show_url(ui, source, worker, url, size);
                if let (Some(w), Some(h)) = (image.width, image.height) {
                    response = response.on_hover_text(format!("{w}×{h}"));
                }
                response.clicked()
            }
            (None, _, Some(path)) => thumbs
                .show_file(ui, worker, path, size)
                .on_hover_text(path.display().to_string())
                .clicked(),
            _ => {
                let (rect, response) = frame(ui, size);
                ui.put(
                    rect,
                    egui::Label::new(RichText::new("empty").color(Color32::GRAY)),
                );
                response.clicked()
            }
        };
        if clicked && len > 0 {
            self.toggle_picker(kind);
        }

        ui.horizontal(|ui| {
            let keeps_current = self.current[k].is_some();
            let back = match self.picked[k] {
                Some(0) => keeps_current.then_some(None),
                Some(i) => Some(Some(i - 1)),
                None => None,
            };
            let forward = match self.picked[k] {
                Some(i) if i + 1 < len => Some(Some(i + 1)),
                None if len > 0 => Some(Some(0)),
                _ => None,
            };
            if ui
                .add_enabled(back.is_some(), egui::Button::new("◀"))
                .clicked()
                && let Some(to) = back
            {
                self.picked[k] = to;
            }
            let open = self.picker == Some(kind);
            if ui
                .add_enabled(len > 0, egui::Button::new("Choose…").selected(open))
                .clicked()
            {
                self.toggle_picker(kind);
            }
            if ui
                .add_enabled(forward.is_some(), egui::Button::new("▶"))
                .clicked()
                && let Some(to) = forward
            {
                self.picked[k] = to;
            }
        });
    }

    fn toggle_picker(&mut self, kind: ArtKind) {
        self.picker = if self.picker == Some(kind) {
            None
        } else {
            Some(kind)
        };
    }

    fn picker_ui(
        &mut self,
        ui: &mut egui::Ui,
        kind: ArtKind,
        thumbs: &mut Thumbs,
        source: &Arc<SteamGridDb>,
        worker: &Worker,
    ) {
        let Load::Ready(list) = &self.lists[kind.index()] else {
            return;
        };
        let size = match kind {
            ArtKind::Portrait => Vec2::new(60.0, 90.0),
            ArtKind::Wide => Vec2::new(120.0, 56.0),
            ArtKind::Hero => Vec2::new(160.0, 52.0),
            ArtKind::Logo => Vec2::new(120.0, 60.0),
            ArtKind::Icon => Vec2::splat(48.0),
        };
        let mut picked = None;
        ui.horizontal_wrapped(|ui| {
            for (i, image) in list.iter().enumerate() {
                let url = image.thumb.as_deref().unwrap_or(&image.url);
                let response = thumbs.show_url(ui, source, worker, url, size);
                if self.picked[kind.index()] == Some(i) {
                    ui.painter().rect_stroke(
                        response.rect.expand(2.0),
                        3.0,
                        ui.visuals().selection.stroke,
                        egui::StrokeKind::Outside,
                    );
                }
                if response.clicked() {
                    picked = Some(i);
                }
            }
        });
        if let Some(i) = picked {
            self.picked[kind.index()] = Some(i);
        }
    }

    fn apply_ui(&mut self, ui: &mut egui::Ui) -> Option<PanelAction> {
        let picks = self.picks();
        let mut action = None;
        ui.horizontal(|ui| {
            let label = format!("Apply art ({})", picks.len());
            if ui
                .add_enabled(
                    !self.applying && !picks.is_empty(),
                    egui::Button::new(RichText::new(label).strong()),
                )
                .on_hover_text("Replaced files are backed up. Steam shows new art after a restart.")
                .on_disabled_hover_text("Pick a new image first")
                .clicked()
            {
                self.applying = true;
                self.result = None;
                action = Some(PanelAction::Apply(picks));
            }
            if self.applying {
                ui.spinner();
            }
        });
        if let Some(result) = &self.result {
            ui.label(RichText::new(result).small());
        }
        action
    }
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(10.0);
    ui.label(
        RichText::new(title.to_uppercase())
            .small()
            .strong()
            .color(Color32::GRAY),
    );
    ui.add_space(2.0);
}

fn game_label(game: &ArtGame) -> String {
    let year = game
        .release_date
        .and_then(|t| jiff::Timestamp::from_second(t).ok())
        .map(|t| t.to_zoned(jiff::tz::TimeZone::UTC).year());
    match year {
        Some(year) => format!("{} ({year})", game.name),
        None => game.name.clone(),
    }
}

fn slot_title(kind: ArtKind) -> &'static str {
    match kind {
        ArtKind::Portrait => "Portrait 600×900",
        ArtKind::Wide => "Wide 920×430",
        ArtKind::Hero => "Hero",
        ArtKind::Logo => "Logo",
        ArtKind::Icon => "Icon",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_scales_wide_images_below_the_texture_limit() {
        let mut png = Vec::new();
        image::RgbaImage::new(8334, 100)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let image = decode(&png).unwrap();
        assert_eq!(image.size[0], MAX_SIDE as usize);
        assert!(image.size[1] <= 13);
    }
}
