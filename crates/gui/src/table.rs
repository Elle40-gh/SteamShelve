//! Pieces shared by the Import and Shortcuts tables.

use eframe::egui::{self, Color32, RichText};

/// Returns `n` and `noun`, with an `s` added unless `n` is 1.
pub fn count(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

/// Shows a group header in a table cell: a collapse arrow, `label` and a grey `detail`.
/// The text is painted across the cells to the right, which group rows leave empty; `view`
/// is the visible table area it is clipped to. Returns the cell's response; a click on it
/// toggles the group.
pub fn group_header(
    ui: &mut egui::Ui,
    view: egui::Rect,
    collapsed: bool,
    label: &str,
    detail: &str,
) -> egui::Response {
    let arrow = if collapsed { "⏵" } else { "⏷" };
    let mut job = egui::text::LayoutJob::default();
    RichText::new(format!("{arrow} {label}"))
        .strong()
        .append_to(
            &mut job,
            ui.style(),
            egui::FontSelection::Default,
            egui::Align::Center,
        );
    RichText::new(format!("   {detail}"))
        .color(Color32::GRAY)
        .append_to(
            &mut job,
            ui.style(),
            egui::FontSelection::Default,
            egui::Align::Center,
        );
    let galley = ui.painter().layout_job(job);
    let rect = ui.max_rect();
    let response = ui
        .allocate_rect(rect, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let band = egui::Rect::from_x_y_ranges(view.x_range(), rect.y_range());
    let pos = egui::pos2(rect.left(), rect.center().y - galley.size().y / 2.0);
    let color = ui.visuals().text_color();
    // `Painter::with_clip_rect` can only narrow the cell's clip rect; a new painter can
    // draw past the cell.
    egui::Painter::new(ui.ctx().clone(), ui.layer_id(), band.intersect(view))
        .galley(pos, galley, color);
    response
}

/// Shows a sortable column title with ⏶ or ⏷ when the table is sorted by `key`. Clicking
/// sorts by `key`; a second click reverses the order.
pub fn sort_header<K: PartialEq + Copy>(
    ui: &mut egui::Ui,
    label: &str,
    key: K,
    sort: &mut K,
    ascending: &mut bool,
) {
    let arrow = match (*sort == key, *ascending) {
        (false, _) => "",
        (true, true) => " ⏶",
        (true, false) => " ⏷",
    };
    let title = RichText::new(format!("{label}{arrow}")).strong();
    if ui
        .add(egui::Button::new(title).frame(false))
        .on_hover_text("Sort; click again to reverse")
        .clicked()
    {
        if *sort == key {
            *ascending = !*ascending;
        } else {
            *sort = key;
            *ascending = true;
        }
    }
}

/// Keeps column widths for the session and adds resize handles to header cells.
pub struct Columns {
    ctx: egui::Context,
    id: egui::Id,
    clip: egui::Rect,
    minimums: Vec<Option<f32>>,
}

impl Columns {
    pub fn new(ui: &egui::Ui, salt: impl egui::AsIdSalt) -> Self {
        Self {
            ctx: ui.ctx().clone(),
            id: ui.make_persistent_id(salt),
            clip: ui.clip_rect(),
            minimums: Vec::new(),
        }
    }

    pub fn column(&mut self, initial: f32, minimum: f32) -> egui_extras::Column {
        let id = self.id.with(self.minimums.len());
        let width = self.ctx.data_mut(|data| {
            let width = data.get_temp::<f32>(id).unwrap_or(initial).max(minimum);
            data.insert_temp(id, width);
            width
        });
        self.minimums.push(Some(minimum));
        egui_extras::Column::exact(width).clip(true)
    }

    pub fn fixed(&mut self, width: f32) -> egui_extras::Column {
        self.minimums.push(None);
        egui_extras::Column::exact(width)
    }

    pub fn header_cell(
        &self,
        header: &mut egui_extras::TableRow<'_, '_>,
        add: impl FnOnce(&mut egui::Ui),
    ) {
        let index = header.col_index();
        header.col(|ui| {
            let rect = ui.max_rect();
            add(ui);
            let Some(minimum) = self.minimums[index] else {
                return;
            };
            let x = rect.right() + ui.spacing().item_spacing.x / 2.0;
            let handle = egui::Rect::from_x_y_ranges(
                x - ui.style().interaction.resize_grab_radius_side
                    ..=x + ui.style().interaction.resize_grab_radius_side,
                rect.y_range(),
            );
            // The handle spans the gap outside the cell. Keep it inside the table view.
            ui.set_clip_rect(self.clip.intersect(handle));
            let id = self.id.with(index);
            let response = ui
                .interact(handle, id, egui::Sense::drag())
                .on_hover_cursor(egui::CursorIcon::ResizeColumn);
            if response.dragged() && response.drag_delta().x != 0.0 {
                let width = (rect.width() + response.drag_delta().x).max(minimum);
                ui.data_mut(|data| data.insert_temp(id, width));
                ui.ctx().request_repaint();
            }
            let stroke = if response.dragged() {
                ui.visuals().widgets.active.bg_stroke
            } else if response.hovered() {
                ui.visuals().widgets.hovered.bg_stroke
            } else {
                ui.visuals().widgets.noninteractive.bg_stroke
            };
            ui.painter()
                .vline(x, rect.y_range().shrink(rect.height() * 0.2), stroke);
        });
    }
}

/// Shows a close button for the active layout.
pub fn cross_button(ui: &mut egui::Ui, enabled: bool) -> egui::Response {
    if crate::layout::touch(ui) {
        return ui.add_enabled(enabled, egui::Button::new("Close"));
    }
    let height = ui.text_style_height(&egui::TextStyle::Body);
    let button = egui::Button::new("")
        .small()
        .min_size(egui::vec2(28.0, height));
    let response = ui.add_enabled(enabled, button);
    let color = if enabled {
        ui.style().interact(&response).fg_stroke.color
    } else {
        ui.visuals().weak_text_color()
    };
    let center = response.rect.center();
    let half = egui::vec2(3.5, 3.5);
    let stroke = egui::Stroke::new(1.5, color);
    let painter = ui.painter();
    painter.line_segment([center - half, center + half], stroke);
    painter.line_segment(
        [
            center + egui::vec2(-half.x, half.y),
            center + egui::vec2(half.x, -half.y),
        ],
        stroke,
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;

    struct Cells {
        header: egui::Rect,
        body: egui::Rect,
    }

    fn harness() -> Harness<'static, Cells> {
        Harness::builder()
            .with_size(egui::vec2(500.0, 300.0))
            .build_ui_state(
                |ui, cells| {
                    let mut columns = Columns::new(ui, "test");
                    egui_extras::TableBuilder::new(ui)
                        .resizable(false)
                        .column(columns.fixed(20.0))
                        .column(columns.column(150.0, 80.0))
                        .column(egui_extras::Column::remainder())
                        .header(24.0, |mut header| {
                            columns.header_cell(&mut header, |_| {});
                            columns.header_cell(&mut header, |ui| {
                                cells.header = ui.max_rect();
                                ui.strong("Name");
                            });
                            header.col(|_| {});
                        })
                        .body(|mut body| {
                            body.row(24.0, |mut row| {
                                row.col(|_| {});
                                row.col(|ui| {
                                    cells.body = ui.max_rect();
                                    ui.label("Game");
                                });
                                row.col(|_| {});
                            });
                        });
                },
                Cells {
                    header: egui::Rect::NOTHING,
                    body: egui::Rect::NOTHING,
                },
            )
    }

    fn border(rect: egui::Rect) -> egui::Pos2 {
        egui::pos2(rect.right() + 4.0, rect.center().y)
    }

    #[test]
    fn body_has_no_resize_handle() {
        let mut harness = harness();
        harness.run();
        let start = border(harness.state().body);
        let width = harness.state().header.width();
        harness.hover_at(start);
        harness.run();
        assert_ne!(
            harness.output().platform_output.cursor_icon,
            egui::CursorIcon::ResizeColumn
        );
        assert!(harness.output().shapes.iter().all(|shape| {
            match &shape.shape {
                egui::Shape::LineSegment { points, .. } => {
                    points[0].x != points[1].x || (points[1].y - points[0].y).abs() <= 24.0
                }
                _ => true,
            }
        }));
        harness.drag_at(start);
        harness.step();
        let end = start + egui::vec2(60.0, 0.0);
        harness.hover_at(end);
        harness.step();
        harness.drop_at(end);
        harness.run();
        assert_eq!(harness.state().header.width(), width);
    }

    #[test]
    fn header_drag_keeps_working_below_header() {
        let mut harness = harness();
        harness.run();
        let start = border(harness.state().header);
        let width = harness.state().header.width();
        harness.hover_at(start);
        harness.run();
        assert_eq!(
            harness.output().platform_output.cursor_icon,
            egui::CursorIcon::ResizeColumn
        );
        harness.drag_at(start);
        harness.step();
        let end = start + egui::vec2(60.0, 70.0);
        harness.hover_at(end);
        harness.step();
        harness.drop_at(end);
        harness.run();
        assert_eq!(harness.state().header.width(), width + 60.0);
    }

    #[test]
    fn header_drag_stops_at_minimum_width() {
        let mut harness = harness();
        harness.run();
        let start = border(harness.state().header);
        harness.hover_at(start);
        harness.run();
        harness.drag_at(start);
        harness.step();
        let end = start - egui::vec2(120.0, 0.0);
        harness.hover_at(end);
        harness.step();
        harness.drop_at(end);
        harness.run();
        assert_eq!(harness.state().header.width(), 80.0);
    }
}
