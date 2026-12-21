//! Game cards for the grid view of both tabs: portrait art, name, and status.

use std::path::Path;
use std::sync::Arc;

use eframe::egui::{self, Color32, RichText, Vec2};
use steamshelve_core::art::SteamGridDb;

use crate::art_panel::{Thumbs, frame};
use crate::worker::Worker;

/// Size of a card's portrait, in the 600×900 ratio Steam uses.
pub fn portrait_size(ui: &egui::Ui) -> Vec2 {
    if crate::layout::touch(ui) && crate::layout::compact(ui.ctx()) {
        Vec2::new(88.0, 132.0)
    } else {
        Vec2::new(120.0, 180.0)
    }
}
/// Space between cards.
const GAP: f32 = 14.0;

/// Where a card's portrait comes from.
pub enum Picture<'a> {
    /// A SteamGridDB image URL; downloading needs `source`.
    Url(&'a str),
    /// A file in `grid/`.
    File(&'a Path),
    /// The portrait is being looked up.
    Loading,
    /// No portrait: the card shows the name.
    None,
}

pub struct Card<'a> {
    pub picture: Picture<'a>,
    pub name: &'a str,
    pub status: (String, Color32),
    /// The game is shown in the art panel.
    pub selected: bool,
    /// The game will be removed or cannot be imported.
    pub dimmed: bool,
}

/// What the user did with a card.
#[derive(Default)]
pub struct CardOutput {
    /// The portrait was clicked.
    pub clicked: bool,
    /// The checkbox changed.
    pub toggled: bool,
}

/// Shows one card. `check` is the import checkbox and whether it can change; `None`
/// shows no checkbox. Returns the portrait's response with what the user did.
pub fn card(
    ui: &mut egui::Ui,
    card: &Card<'_>,
    check: Option<(&mut bool, bool)>,
    thumbs: &mut Thumbs,
    source: Option<&Arc<SteamGridDb>>,
    worker: &Worker,
) -> CardOutput {
    let mut output = CardOutput::default();
    let portrait = portrait_size(ui);
    ui.vertical(|ui| {
        ui.set_width(portrait.x);
        if card.dimmed {
            ui.multiply_opacity(0.5);
        }
        let response = match (&card.picture, source) {
            (Picture::Url(url), Some(source)) => thumbs.show_url(ui, source, worker, url, portrait),
            (Picture::File(path), _) => thumbs.show_file(ui, worker, path, portrait),
            (Picture::Loading, _) => {
                let (rect, response) = frame(ui, portrait);
                egui::Spinner::new().paint_at(ui, rect.shrink(portrait.x / 3.0));
                response
            }
            _ => {
                let (rect, response) = frame(ui, portrait);
                let name = RichText::new(card.name).color(Color32::GRAY);
                ui.put(rect.shrink(8.0), egui::Label::new(name).wrap());
                response
            }
        };
        if card.selected {
            ui.painter().rect_stroke(
                response.rect.expand(2.0),
                3.0,
                ui.visuals().selection.stroke,
                egui::StrokeKind::Outside,
            );
        }
        output.clicked = response
            .on_hover_text(format!("{}\nClick to choose art", card.name))
            .clicked();
        ui.horizontal(|ui| {
            if let Some((checked, enabled)) = check {
                output.toggled = ui
                    .add_enabled(enabled, egui::Checkbox::without_text(checked))
                    .changed();
            }
            ui.add(egui::Label::new(RichText::new(card.name).strong()).truncate());
        });
        let (text, color) = &card.status;
        ui.add(egui::Label::new(RichText::new(text).small().color(*color)).truncate());
    });
    output
}

/// Shows `items` in rows of cards that fill the available width, calling `show` for each
/// item. egui's wrapping layouts do not wrap child layouts such as cards, so the rows are
/// built here.
pub fn rows<T: Copy>(ui: &mut egui::Ui, items: &[T], mut show: impl FnMut(&mut egui::Ui, T)) {
    let per_row = ((ui.available_width() + GAP) / (portrait_size(ui).x + GAP)).floor() as usize;
    for chunk in items.chunks(per_row.max(1)) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for &item in chunk {
                show(ui, item);
            }
        });
        ui.add_space(GAP);
    }
}

/// Shows the list/grid switch for `grid`.
pub fn view_switch(ui: &mut egui::Ui, grid: &mut bool) {
    ui.selectable_value(grid, false, "☰ List");
    ui.selectable_value(grid, true, "⊞ Grid");
}

#[cfg(test)]
mod tests {
    use eframe::egui;

    /// Symbols must come from the bundled fonts. Symbols missing there are drawn from
    /// system fonts, which differ between Linux and Windows.
    #[test]
    fn symbols_have_bundled_glyphs() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {});
        output.textures_delta.clear();
        let missing: String = ctx.fonts_mut(|fonts| {
            "☰⊞⏵⏷⏶⏺✔🗙↺☁⚠▶◀•…·×—"
                .chars()
                .filter(|&c| !fonts.has_glyph(&egui::FontId::proportional(14.0), c))
                .collect()
        });
        assert_eq!(missing, "");
    }
}
