//! Shared ordinary buttons for collapsing workspace and conversation panels.
use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, Vec2};

pub fn panel_button(ui: &mut egui::Ui, right: bool, collapsed: bool) -> egui::Response {
    let label = format!(
        "{} 패널 {}",
        if right { "오른쪽" } else { "왼쪽" },
        if collapsed { "펼치기" } else { "접기" }
    );
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &label)
    });
    let painter = ui.painter();
    let active = response.hovered() || response.has_focus();
    if active {
        painter.rect_filled(rect, 4.0, Color32::from_gray(245));
    }
    let stroke = Stroke::new(1.2_f32, Color32::from_gray(if active { 30 } else { 110 }));
    let outline = Rect::from_center_size(rect.center(), Vec2::new(18.0, 15.0));
    painter.rect_stroke(outline, 2.0, stroke, egui::StrokeKind::Inside);
    let divider = if right {
        outline.right() - 5.0
    } else {
        outline.left() + 5.0
    };
    painter.line_segment(
        [
            Pos2::new(divider, outline.top()),
            Pos2::new(divider, outline.bottom()),
        ],
        stroke,
    );
    let center = rect.center() + Vec2::new(if right { -2.0 } else { 2.0 }, 0.0);
    let direction = if right != collapsed { 1.0 } else { -1.0 };
    painter.add(egui::Shape::line(
        vec![
            center + Vec2::new(-direction * 1.5, -3.0),
            center + Vec2::new(direction * 1.5, 0.0),
            center + Vec2::new(-direction * 1.5, 3.0),
        ],
        stroke,
    ));
    response.on_hover_text(label)
}
