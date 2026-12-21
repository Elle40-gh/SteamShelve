//! Applies the saved touch layout to controls and text.

use eframe::egui::{self, TextStyle};

pub const TARGET: f32 = 46.0;

/// Reserves space for Steam's bars in the Gamescope session.
pub fn steam_insets(input: &mut egui::RawInput) {
    if std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| {
        desktop
            .split(':')
            .any(|name| name.eq_ignore_ascii_case("gamescope"))
    }) {
        inset(input);
    }
}

fn inset(input: &mut egui::RawInput) {
    let mut insets = input.safe_area_insets.unwrap_or_default();
    insets.0.top = insets.0.top.max(36.0);
    insets.0.bottom = insets.0.bottom.max(36.0);
    input.safe_area_insets = Some(insets);
}

/// Keeps panels inside the vertical safe area.
pub fn reserve_insets(ui: &mut egui::Ui) {
    let viewport = ui.ctx().viewport_rect();
    let safe = ui.ctx().content_rect();
    let top = safe.top() - viewport.top();
    let bottom = viewport.bottom() - safe.bottom();
    if top > 0.0 {
        egui::Panel::top("safe-top")
            .frame(egui::Frame::NONE)
            .exact_size(top)
            .show(ui, |_| {});
    }
    if bottom > 0.0 {
        egui::Panel::bottom("safe-bottom")
            .frame(egui::Frame::NONE)
            .exact_size(bottom)
            .show(ui, |_| {});
    }
}

/// Returns whether the touch layout has less than 560 points of usable height.
pub fn compact(ctx: &egui::Context) -> bool {
    ctx.content_rect().height() < 560.0
}

/// Applies touch sizing and restores the desktop style when disabled.
pub fn configure(ctx: &egui::Context, touch: bool) {
    let id = egui::Id::unique("touch-layout");
    let current = ctx.global_style();
    let theme = ctx.theme();
    let compact = touch && compact(ctx);
    let target = if compact { 40.0 } else { TARGET };
    let base = ctx.data_mut(|data| {
        if data.get_temp::<(bool, bool, egui::Theme)>(id) == Some((touch, compact, theme)) {
            return None;
        }
        let base = data
            .get_temp::<egui::Style>(id.with(("desktop", theme)))
            .unwrap_or_else(|| current.as_ref().clone());
        data.insert_temp(id.with(("desktop", theme)), base.clone());
        data.insert_temp(id, (touch, compact, theme));
        Some(base)
    });
    if let Some(mut style) = base {
        if touch {
            style.spacing.interact_size = egui::vec2(target, target);
            style.spacing.button_padding = egui::vec2(14.0, if compact { 7.0 } else { 12.0 });
            style.spacing.item_spacing = egui::vec2(10.0, if compact { 5.0 } else { 10.0 });
            style.spacing.icon_width = 24.0;
            style.spacing.icon_width_inner = 16.0;
            style.spacing.combo_height = 280.0;
            style.spacing.scroll.bar_width = 12.0;
            style.spacing.scroll.floating = false;
            for text in [TextStyle::Body, TextStyle::Button, TextStyle::Monospace] {
                style.text_styles.get_mut(&text).unwrap().size = 16.0;
            }
            style.text_styles.get_mut(&TextStyle::Small).unwrap().size = 14.0;
        }
        ctx.set_global_style(style);
    }
}

/// Returns whether touch sizing is enabled.
pub fn touch(ui: &egui::Ui) -> bool {
    ui.ctx().data(|data| {
        data.get_temp::<(bool, bool, egui::Theme)>(egui::Id::unique("touch-layout"))
            .is_some_and(|(touch, _, _)| touch)
    })
}

/// Shows a centred dialog with `title`, the content of `add`, and Done. Returns true when
/// Done, Escape or a click outside closes it.
pub fn sheet(ctx: &egui::Context, title: &str, add: impl FnOnce(&mut egui::Ui)) -> bool {
    let mut done = false;
    let screen = ctx.content_rect();
    let response = egui::Modal::new(egui::Id::unique(("touch-sheet", title))).show(ctx, |ui| {
        ui.set_width((screen.width() - 48.0).clamp(240.0, 640.0));
        ui.heading(title);
        ui.add_space(4.0);
        egui::ScrollArea::vertical()
            .max_height((screen.height() - 200.0).max(160.0))
            .show(ui, add);
        ui.separator();
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            done = ui.button("Done").clicked();
        });
    });
    done || response.should_close()
}

/// Shows a full-width dialog button with `note` at its right end. Shows `note` also when
/// the button is disabled, so the reason stays visible without hover.
pub fn sheet_item(
    ui: &mut egui::Ui,
    enabled: bool,
    label: impl Into<String>,
    note: &str,
) -> egui::Response {
    let note = egui::RichText::new(note).small().color(egui::Color32::GRAY);
    ui.add_enabled(
        enabled,
        egui::Button::new(label.into())
            .right_text(note)
            .min_size(egui::vec2(ui.available_width(), TARGET + 8.0)),
    )
}

/// Shows a small grey section title.
pub fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(8.0);
    ui.label(
        egui::RichText::new(title.to_uppercase())
            .small()
            .color(egui::Color32::GRAY),
    );
}

/// Shows a list row that responds to clicks as a whole. Widgets inside it keep their own
/// clicks. Returns the row's response, labelled `label` for screen readers.
pub fn row(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) -> egui::Response {
    let response = ui
        .scope_builder(egui::UiBuilder::new().sense(egui::Sense::click()), |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.set_min_height(ui.spacing().interact_size.y + 2.0 * ui.spacing().item_spacing.y);
                add(ui);
            });
        })
        .response;
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    response
}

/// Shows a button with the active layout's size.
pub fn small_button(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) -> egui::Response {
    if touch(ui) {
        ui.button(text)
    } else {
        ui.small_button(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_touch_windows_keep_buttons_and_reserve_space_for_bars() {
        let ctx = egui::Context::default();
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(960.0, 600.0),
            )),
            ..Default::default()
        };
        inset(&mut input);
        let mut output = ctx.run_ui(input, |ui| {
            configure(ui.ctx(), true);
            reserve_insets(ui);
            assert_eq!(ui.available_rect_before_wrap().top(), 36.0);
            assert_eq!(ui.available_rect_before_wrap().bottom(), 564.0);
            assert_eq!(ui.ctx().global_style().spacing.interact_size.y, 40.0);
        });
        output.textures_delta.clear();
    }

    #[test]
    fn switching_back_restores_the_desktop_style() {
        let ctx = egui::Context::default();
        let desktop = ctx.global_style();
        configure(&ctx, true);
        assert_eq!(ctx.global_style().spacing.interact_size.y, TARGET);
        configure(&ctx, true);
        configure(&ctx, false);
        assert_eq!(*ctx.global_style(), *desktop);
    }
    #[test]
    fn both_themes_keep_touch_sizes_and_restore_their_colors() {
        let ctx = egui::Context::default();
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            ctx.set_theme(theme);
            let desktop = ctx.global_style();
            configure(&ctx, true);
            assert_eq!(ctx.global_style().spacing.interact_size.y, TARGET);
            configure(&ctx, false);
            assert_eq!(*ctx.global_style(), *desktop);
        }
    }
}
