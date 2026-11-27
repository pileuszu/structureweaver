//! Shared panel geometry and icons from the bundled official Lucide icon font.
use eframe::egui::{
    self, Align, Align2, Color32, FontDefinitions, FontFamily, FontId, Painter, Rect, Response,
    RichText, Sense, Stroke, Vec2,
};

const FONT_NAME: &str = "StructureWeaver Lucide";
const FONT_BYTES: &[u8] = include_bytes!("../assets/icons/lucide/lucide.ttf");
const MUTED: Color32 = Color32::from_rgb(91, 107, 130);
const TEXT: Color32 = Color32::from_rgb(52, 68, 95);
const LINE: Color32 = Color32::from_rgb(220, 227, 237);
const ACCENT: Color32 = Color32::from_rgb(0, 122, 86);
const HOVER: Color32 = Color32::from_rgb(237, 242, 248);

#[derive(Clone, Copy, Debug)]
pub enum Icon {
    Chat,
    File,
    Settings,
    Grid,
    Relations,
    Server,
    Model,
    Plus,
    Send,
    Copy,
    Check,
    Minus,
    Fit,
    Download,
    FolderPlus,
    PanelLeftOpen,
    PanelLeftClose,
    PanelRightOpen,
    PanelRightClose,
}

impl Icon {
    /// Codepoints pinned to the bundled Lucide static-font 1.81.0 release.
    fn glyph(self) -> char {
        let codepoint = match self {
            Self::Chat => 57623,
            Self::File => 58150,
            Self::Settings => 57684,
            Self::Grid => 58105,
            Self::Relations => 57637,
            Self::Server => 57683,
            Self::Model => 57513,
            Self::Plus => 57661,
            Self::Send => 57418,
            Self::Copy => 57502,
            Self::Check => 57452,
            Self::Minus => 57628,
            Self::Fit => 57618,
            Self::Download => 57522,
            Self::FolderPlus => 57561,
            Self::PanelLeftOpen => 57885,
            Self::PanelLeftClose => 57884,
            Self::PanelRightOpen => 58420,
            Self::PanelRightClose => 58418,
        };
        char::from_u32(codepoint).expect("Lucide codepoint is a valid Unicode scalar")
    }
}

pub fn install(fonts: &mut FontDefinitions) {
    fonts.font_data.insert(
        FONT_NAME.into(),
        egui::FontData::from_static(FONT_BYTES).into(),
    );
    // A dedicated family keeps private-use icon glyphs out of document typography.
    fonts
        .families
        .insert(FontFamily::Name(FONT_NAME.into()), vec![FONT_NAME.into()]);
}

pub fn paint_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let size = rect.width().min(rect.height()).clamp(0.0, 18.0);
    if size == 0.0 {
        return;
    }
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        icon.glyph(),
        FontId::new(size, FontFamily::Name(FONT_NAME.into())),
        color,
    );
}

pub fn icon_button(ui: &mut egui::Ui, icon: Icon, label: &str) -> Response {
    icon_button_colored(ui, icon, label, MUTED)
}

pub fn icon_button_colored(ui: &mut egui::Ui, icon: Icon, label: &str, color: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    let painter = ui.painter();
    if response.hovered() && ui.is_enabled() {
        painter.rect_filled(rect, 6.0, HOVER);
    }
    if response.has_focus() {
        painter.rect_stroke(
            rect.shrink(1.0),
            5.0,
            Stroke::new(2.0_f32, ACCENT),
            egui::StrokeKind::Inside,
        );
    }
    paint_icon(
        painter,
        Rect::from_center_size(rect.center(), Vec2::splat(18.0)),
        icon,
        color,
    );
    response.on_hover_text(label)
}

pub fn panel_button(ui: &mut egui::Ui, right: bool, collapsed: bool) -> Response {
    let icon = match (right, collapsed) {
        (false, false) => Icon::PanelLeftClose,
        (false, true) => Icon::PanelLeftOpen,
        (true, false) => Icon::PanelRightClose,
        (true, true) => Icon::PanelRightOpen,
    };
    let label = format!(
        "{} 패널 {}",
        if right { "오른쪽" } else { "왼쪽" },
        if collapsed { "펼치기" } else { "접기" }
    );
    icon_button(ui, icon, &label)
}

/// A shared 40-point panel header; the caller supplies title and contextual actions.
pub fn panel_header<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let width = ui.available_width();
    let response = egui::Frame::NONE
        .fill(Color32::WHITE)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            let content_width = (width - 16.0).max(0.0);
            ui.set_min_width(content_width);
            ui.set_max_width(content_width);
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);
            ui.allocate_ui_with_layout(
                Vec2::new(content_width, 28.0),
                egui::Layout::left_to_right(Align::Center),
                add,
            )
            .inner
        });
    ui.painter().line_segment(
        [
            response.response.rect.left_bottom(),
            response.response.rect.right_bottom(),
        ],
        Stroke::new(1.0_f32, LINE),
    );
    response.inner
}

pub fn title(ui: &mut egui::Ui, icon: Icon, text: &str) {
    let previous_spacing = ui.spacing().item_spacing.x;
    ui.spacing_mut().item_spacing.x = 7.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
    paint_icon(ui.painter(), rect, icon, MUTED);
    let font = FontId::new(14.0, FontFamily::Name("Pretendard SemiBold".into()));
    let width = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font.clone(), TEXT)
        .size()
        .x;
    ui.add_sized(
        Vec2::new(width.min(ui.available_width()).max(0.0), 20.0),
        egui::Label::new(RichText::new(text).font(font).color(TEXT)).truncate(),
    );
    ui.spacing_mut().item_spacing.x = previous_spacing;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shared_icon_has_the_pinned_lucide_outline() {
        let face = ttf_parser::Face::parse(FONT_BYTES, 0).unwrap();
        let codepoints: std::collections::HashMap<String, u32> =
            serde_json::from_str(include_str!("../assets/icons/lucide/codepoints.json")).unwrap();
        for (icon, name) in [
            (Icon::Chat, "message-square"),
            (Icon::File, "file-spreadsheet"),
            (Icon::Settings, "settings"),
            (Icon::Grid, "table-2"),
            (Icon::Relations, "network"),
            (Icon::Server, "server"),
            (Icon::Model, "cpu"),
            (Icon::Plus, "plus"),
            (Icon::Send, "arrow-up"),
            (Icon::Copy, "copy"),
            (Icon::Check, "check"),
            (Icon::Minus, "minus"),
            (Icon::Fit, "maximize"),
            (Icon::Download, "download"),
            (Icon::FolderPlus, "folder-plus"),
            (Icon::PanelLeftOpen, "panel-left-open"),
            (Icon::PanelLeftClose, "panel-left-close"),
            (Icon::PanelRightOpen, "panel-right-open"),
            (Icon::PanelRightClose, "panel-right-close"),
        ] {
            assert_eq!(icon.glyph() as u32, codepoints[name], "{name}");
            let glyph = face
                .glyph_index(icon.glyph())
                .unwrap_or_else(|| panic!("missing {name}"));
            assert_ne!(glyph.0, 0, "{name} maps to .notdef");
            let bounds = face
                .glyph_bounding_box(glyph)
                .unwrap_or_else(|| panic!("empty {name}"));
            assert!(
                bounds.x_max > bounds.x_min && bounds.y_max > bounds.y_min,
                "{name}"
            );
        }
    }
}
