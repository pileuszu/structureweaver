//! Read-only worksheet canvas. Source formatting is independent of application chrome.
use crate::{domain::*, number_format};
use eframe::egui::{
    self, Align, Align2, Color32, FontFamily, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::PathBuf,
};

const GREEN: Color32 = Color32::from_rgb(0, 122, 86);
const GRID: Color32 = Color32::from_rgb(218, 222, 225);
const HEADER: Color32 = Color32::from_rgb(245, 247, 248);
const HEADER_W: f32 = 48.0;
const HEADER_H: f32 = 25.0;

// Excel for macOS displays document points in logical screen points. Windows and
// Linux worksheet coordinates use the conventional 96-dpi conversion instead.
const POINT_SCALE: f32 = if cfg!(target_os = "macos") {
    1.0
} else {
    96.0 / 72.0
};

const FORMULA_COLOR: Color32 = Color32::from_rgb(217, 70, 239);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegionMode {
    Hidden,
    Tables,
    Classification,
    Both,
}
impl RegionMode {
    fn tables(self) -> bool {
        matches!(self, Self::Tables | Self::Both)
    }
    fn classification(self) -> bool {
        matches!(self, Self::Classification | Self::Both)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegionRole {
    Table,
    Title,
    ColumnHeader,
    RowHeader,
    Data,
}
impl RegionRole {
    fn label(self) -> &'static str {
        match self {
            Self::Table => "테이블",
            Self::Title => "제목",
            Self::ColumnHeader => "열 헤더",
            Self::RowHeader => "행 헤더",
            Self::Data => "데이터",
        }
    }
    fn color(self) -> Color32 {
        match self {
            Self::Table => GREEN,
            Self::Title => Color32::from_rgb(124, 58, 237),
            Self::ColumnHeader => Color32::from_rgb(37, 99, 235),
            Self::RowHeader => Color32::from_rgb(217, 119, 6),
            Self::Data => Color32::from_rgb(5, 150, 105),
        }
    }
    fn fill(self) -> Color32 {
        match self {
            Self::Table => Color32::TRANSPARENT,
            Self::Title => Color32::from_rgba_unmultiplied(124, 58, 237, 28),
            Self::ColumnHeader => Color32::from_rgba_unmultiplied(59, 130, 246, 33),
            Self::RowHeader => Color32::from_rgba_unmultiplied(245, 158, 11, 36),
            Self::Data => Color32::from_rgba_unmultiplied(16, 185, 129, 26),
        }
    }
}

struct DisplayRegion<'a> {
    bounds: Bounds,
    role: RegionRole,
    table_name: &'a str,
}

fn table_regions<'a>(tables: &[&'a Table], mode: RegionMode) -> Vec<DisplayRegion<'a>> {
    let mut regions = Vec::new();
    for table in tables {
        if mode.tables() && table.bounds.valid() {
            regions.push(DisplayRegion {
                bounds: table.bounds,
                role: RegionRole::Table,
                table_name: &table.name,
            });
        }
        if mode.classification() {
            for (bounds, role) in [
                (table.title, RegionRole::Title),
                (table.column_header, RegionRole::ColumnHeader),
                (table.row_header, RegionRole::RowHeader),
                (Some(table.data), RegionRole::Data),
            ] {
                if let Some(bounds) = bounds.filter(|bounds| bounds.valid()) {
                    regions.push(DisplayRegion {
                        bounds,
                        role,
                        table_name: &table.name,
                    });
                }
            }
        }
    }
    regions
}

fn cell_type_legend() -> [(&'static str, Color32); 6] {
    [
        ("문자", Color32::from_rgb(245, 158, 11)),
        ("숫자", Color32::from_rgb(34, 197, 94)),
        ("날짜", Color32::from_rgb(59, 130, 246)),
        ("논리", Color32::from_rgb(139, 92, 246)),
        ("오류", Color32::from_rgb(239, 68, 68)),
        ("계산값 없음", Color32::from_rgb(100, 116, 139)),
    ]
}
fn cell_type_color(cell: &Cell) -> Option<Color32> {
    let index = match cell.kind {
        CellKind::Text => 0,
        CellKind::Number => 1,
        CellKind::Date => 2,
        CellKind::Boolean => 3,
        CellKind::Error => 4,
        CellKind::Empty if cell.formula.is_some() => 5,
        CellKind::Empty => return None,
    };
    cell.has_content().then_some(cell_type_legend()[index].1)
}
fn cell_type_label(cell: &Cell) -> &'static str {
    match cell.kind {
        CellKind::Text => "문자",
        CellKind::Number => "숫자",
        CellKind::Date => "날짜",
        CellKind::Boolean => "논리",
        CellKind::Error => "오류",
        CellKind::Empty if cell.formula.is_some() => "계산값 없음",
        CellKind::Empty => "빈 셀",
    }
}
fn paint_cell_type(p: &egui::Painter, cell: &Cell, rect: Rect, z: f32) {
    if let Some(color) = cell_type_color(cell) {
        p.rect_filled(
            rect,
            0.0,
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 54),
        );
        p.rect_stroke(
            rect,
            0.0,
            Stroke::new(
                z.max(0.5),
                Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 215),
            ),
            egui::StrokeKind::Inside,
        );
    }
    if cell.formula.is_some() && rect.width() > 4.0 * z && rect.height() > 4.0 * z {
        p.rect_stroke(
            rect.shrink(2.0 * z),
            0.0,
            Stroke::new(
                (2.0 * z).max(1.0),
                Color32::from_rgba_unmultiplied(
                    FORMULA_COLOR.r(),
                    FORMULA_COLOR.g(),
                    FORMULA_COLOR.b(),
                    235,
                ),
            ),
            egui::StrokeKind::Inside,
        );
    }
}

/// Fixed-size legend rows never contribute intrinsic text width to the sidebar.
fn legend_rows(ui: &mut egui::Ui, entries: &[(&str, Color32)]) {
    let width = ui.available_width().max(1.0);
    let column_width = width / 2.0;
    let rows = entries.len().div_ceil(2);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, rows as f32 * 20.0), Sense::hover());
    for (index, (label, color)) in entries.iter().enumerate() {
        let cell = Rect::from_min_size(
            rect.min + Vec2::new((index % 2) as f32 * column_width, (index / 2) as f32 * 20.0),
            Vec2::new(column_width, 20.0),
        );
        let painter = ui.painter().with_clip_rect(ui.clip_rect().intersect(cell));
        painter.circle_filled(cell.left_center() + Vec2::new(4.0, 0.0), 3.0, *color);
        if column_width <= 14.0 {
            continue;
        }
        let text_rect = Rect::from_min_max(cell.min + Vec2::new(14.0, 0.0), cell.max);
        let mut label_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(text_rect)
                .layout(egui::Layout::left_to_right(Align::Center)),
        );
        label_ui.set_clip_rect(ui.clip_rect().intersect(text_rect));
        label_ui.add(
            egui::Label::new(
                RichText::new(*label)
                    .size(11.5)
                    .color(Color32::from_rgb(91, 107, 130)),
            )
            .truncate()
            .halign(Align::LEFT),
        );
    }
}

pub struct SheetView {
    page: String,
    zoom: f32,
    show_hidden: bool,
    cell_types: bool,
    regions: RegionMode,
    cells: HashMap<(u32, u32), usize>,
    rows: Axis,
    cols: Axis,
    digit_width: f32,
    previous_selection: (u32, u32),
    scroll_to_selection: bool,
    fonts: SourceFonts,
    conditional: crate::conditional::PreparedConditional,
    display_cells: HashMap<(u32, u32), Cell>,
    drawings: crate::drawings::DrawingRenderer,
}

impl SheetView {
    pub fn invalidate(&mut self) {
        self.page.clear();
    }

    pub fn new(fonts: egui::FontDefinitions) -> Self {
        Self {
            page: String::new(),
            zoom: 1.0,
            show_hidden: false,
            cell_types: false,
            regions: RegionMode::Hidden,
            cells: HashMap::new(),
            rows: Axis::default(),
            cols: Axis::default(),
            digit_width: if cfg!(target_os = "macos") { 6.0 } else { 7.0 },
            previous_selection: (0, 0),
            scroll_to_selection: false,
            fonts: SourceFonts::new(fonts),
            conditional: Default::default(),
            display_cells: HashMap::new(),
            drawings: Default::default(),
        }
    }

    /// Overlay controls belong in the file panel; worksheet commands use the canvas menu.
    pub fn display_options(&mut self, ui: &mut egui::Ui, tables: &[&Table]) {
        ui.checkbox(
            &mut self.cell_types,
            RichText::new("셀 타입 색상").size(13.0),
        )
        .on_hover_text("저장된 셀 값의 타입입니다. 분석된 제목·헤더·값 영역과는 별개입니다.");
        if self.cell_types {
            ui.add_space(4.0);
            let mut entries = cell_type_legend().to_vec();
            entries.push(("수식 테두리", FORMULA_COLOR));
            legend_rows(ui, &entries);
        }
        ui.add_space(8.0);
        let mut show_tables = self.regions.tables();
        let mut show_classification = self.regions.classification();
        ui.add_enabled(
            !tables.is_empty(),
            egui::Checkbox::new(&mut show_tables, RichText::new("테이블 영역").size(13.0)),
        );
        ui.add_space(8.0);
        ui.add_enabled(
            !tables.is_empty(),
            egui::Checkbox::new(
                &mut show_classification,
                RichText::new("영역 분류").size(13.0),
            ),
        );
        self.regions = match (show_tables, show_classification) {
            (false, false) => RegionMode::Hidden,
            (true, false) => RegionMode::Tables,
            (false, true) => RegionMode::Classification,
            (true, true) => RegionMode::Both,
        };
        ui.add_space(4.0);
        if tables.is_empty() {
            ui.add(
                egui::Label::new(
                    RichText::new("분석 후 경계 상자를 표시할 수 있어요.")
                        .size(11.5)
                        .color(Color32::from_rgb(91, 107, 130)),
                )
                .wrap(),
            );
        } else if self.regions != RegionMode::Hidden {
            let mut entries = Vec::new();
            if show_tables {
                entries.push(("테이블", GREEN));
            }
            if show_classification {
                for role in [
                    RegionRole::Title,
                    RegionRole::ColumnHeader,
                    RegionRole::RowHeader,
                    RegionRole::Data,
                ] {
                    entries.push((role.label(), role.color()));
                }
            }
            legend_rows(ui, &entries);
        }
    }

    /// Contextual worksheet commands leave the canvas edge-to-edge.
    fn controls(
        &mut self,
        ui: &mut egui::Ui,
        page_key: &str,
        grid: &Grid,
        selection: (&mut u32, &mut u32),
    ) {
        // The canvas prepares the selected sheet before opening its contextual commands.
        let ready = self.page == page_key;
        let (selected_row, selected_col) = selection;
        ui.add_enabled_ui(ready, |ui| {
            ui.horizontal(|ui| {
                let bounds = merge_at(grid, *selected_row, *selected_col).unwrap_or(Bounds {
                    top: *selected_row,
                    left: *selected_col,
                    bottom: *selected_row,
                    right: *selected_col,
                });
                ui.menu_button(format!("셀 {}", address(bounds.top, bounds.left)), |ui| {
                    ui.set_max_width(420.0);
                    ui.label(RichText::new("원본 셀 · 읽기 전용").strong());
                    egui::ScrollArea::vertical()
                        .id_salt("source-cell-information")
                        .max_height(210.0)
                        .show(ui, |ui| {
                            if let Some(cell) = grid.cell(bounds.top, bounds.left) {
                                if let Some(formula) = &cell.formula {
                                    ui.label(RichText::new("수식").small().color(Color32::GRAY));
                                    ui.add(egui::Label::new(format!("={formula}")).wrap());
                                    ui.separator();
                                }
                                ui.label(RichText::new("값").small().color(Color32::GRAY));
                                ui.add(
                                    egui::Label::new(if cell.value.is_empty() {
                                        "빈 셀"
                                    } else {
                                        &cell.value
                                    })
                                    .wrap(),
                                );
                            } else {
                                ui.label("빈 셀");
                            }
                        });
                });
                ui.menu_button("이동", |ui| {
                    let mut jump = false;
                    ui.horizontal(|ui| {
                        ui.label("행");
                        jump |= ui
                            .add(
                                egui::DragValue::new(selected_row)
                                    .range(1..=self.rows.count().max(1))
                                    .speed(1),
                            )
                            .changed();
                        ui.label("열");
                        jump |= ui
                            .add(
                                egui::DragValue::new(selected_col)
                                    .range(1..=self.cols.count().max(1))
                                    .speed(1),
                            )
                            .changed();
                    });
                    if ui.button("선택한 셀로 이동").clicked() {
                        jump = true;
                        ui.close_menu();
                    }
                    if jump
                        && !self.show_hidden
                        && (grid.hidden_rows.contains(selected_row)
                            || grid.hidden_cols.contains(selected_col))
                    {
                        self.show_hidden = true;
                        self.rebuild_axes(grid);
                    }
                    self.scroll_to_selection |= jump;
                });
            });
            ui.horizontal(|ui| {
                let mut percent = (self.zoom * 100.0).round();
                if ui
                    .add(
                        egui::DragValue::new(&mut percent)
                            .range(35.0..=200.0)
                            .suffix("%")
                            .speed(5.0),
                    )
                    .changed()
                {
                    self.zoom = percent / 100.0;
                }
                if ui.small_button("100%").clicked() {
                    self.zoom = 1.0;
                }
                if !grid.hidden_rows.is_empty() || !grid.hidden_cols.is_empty() {
                    ui.menu_button("보기", |ui| {
                        if !grid.hidden_rows.is_empty() || !grid.hidden_cols.is_empty() {
                            if ui
                                .add_enabled(
                                    !self.show_hidden,
                                    egui::Button::new("숨김 행·열 모두 표시"),
                                )
                                .clicked()
                            {
                                self.show_hidden = true;
                                self.rebuild_axes(grid);
                                self.scroll_to_selection = true;
                                ui.close_menu();
                            }
                            if ui
                                .add_enabled(
                                    self.show_hidden,
                                    egui::Button::new("원본 숨김 상태로 복원"),
                                )
                                .clicked()
                            {
                                self.show_hidden = false;
                                self.rebuild_axes(grid);
                                ui.close_menu();
                            }
                        }
                    });
                }
            });
            if !grid.layout.unsupported_features.is_empty()
                || !self.fonts.missing.is_empty()
                || !self.conditional.warnings.is_empty()
            {
                ui.menu_button(
                    RichText::new("표시 정보").color(Color32::from_rgb(145, 98, 18)),
                    |ui| {
                        ui.set_max_width(420.0);
                        egui::ScrollArea::vertical()
                            .max_height(240.0)
                            .show(ui, |ui| {
                                for feature in &grid.layout.unsupported_features {
                                    ui.label(feature);
                                }
                                for feature in &self.conditional.warnings {
                                    ui.label(feature);
                                }
                                if !self.fonts.missing.is_empty() {
                                    ui.label(format!(
                                        "설치되지 않은 원본 글꼴을 대체했습니다: {}",
                                        self.fonts
                                            .missing
                                            .iter()
                                            .cloned()
                                            .collect::<Vec<_>>()
                                            .join(", ")
                                    ));
                                }
                            });
                    },
                );
            }
        });
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        page_key: &str,
        grid: &Grid,
        selection: (&mut u32, &mut u32),
        tables: &[&Table],
    ) {
        let (selected_row, selected_col) = selection;
        let fresh = self.page != page_key;
        if fresh {
            self.page = page_key.into();
            self.zoom = (grid.layout.zoom_scale / 100.0).clamp(0.35, 2.0);
            self.cells = grid
                .cells
                .iter()
                .enumerate()
                .map(|(i, c)| ((c.row, c.col), i))
                .collect();
            self.conditional = crate::conditional::prepare(grid, &grid.layout.conditional_formats);
            self.display_cells.clear();
            self.drawings.clear();
            for (&(row, col), appearance) in &self.conditional.cells {
                let mut cell = self
                    .cells
                    .get(&(row, col))
                    .and_then(|&i| grid.cells.get(i))
                    .cloned()
                    .unwrap_or_else(|| Cell {
                        row,
                        col,
                        style: grid
                            .layout
                            .row_styles
                            .get(&row)
                            .or_else(|| grid.layout.column_styles.get(&col))
                            .unwrap_or(&grid.layout.default_style)
                            .clone(),
                        ..Default::default()
                    });
                appearance.style.apply(&mut cell.style);
                if appearance.style.number_format.is_some() {
                    cell.display_value = None;
                }
                self.display_cells.insert((row, col), cell);
            }
            self.show_hidden = false;
            self.rows = Axis::default();
            self.cols = Axis::default();
            self.rebuild_axes(grid);
            self.previous_selection = (0, 0);
            self.scroll_to_selection = true;
            self.fonts.prepare(ui.ctx(), grid, &self.display_cells);
        } else {
            self.fonts.pending = false;
            let normal_style = grid
                .layout
                .normal_style
                .as_ref()
                .unwrap_or(&grid.layout.default_style);
            let font = FontId::new(
                normal_style.font_size * POINT_SCALE,
                self.fonts.family(normal_style),
            );
            let measured = ('0'..='9')
                .map(|ch| {
                    ui.painter()
                        .layout_no_wrap(ch.to_string(), font.clone(), Color32::BLACK)
                        .size()
                        .x
                })
                .fold(0.0_f32, f32::max)
                .round()
                .max(1.0);
            if (measured - self.digit_width).abs() > 0.1 {
                self.digit_width = measured;
                self.rebuild_axes(grid);
            }
        }
        if self.previous_selection != (*selected_row, *selected_col) {
            self.scroll_to_selection = true;
            if !self.show_hidden
                && (grid.hidden_rows.contains(selected_row)
                    || grid.hidden_cols.contains(selected_col))
            {
                self.show_hidden = true;
                self.rebuild_axes(grid);
            }
        }
        let mut extent = Vec2::ZERO;
        for object in &grid.layout.drawings {
            let rect = self.drawing_rect(&object.anchor, Pos2::ZERO, 1.0);
            let outset = object.visual_outset(rect.size(), 1.0);
            let rotation = if object.rotation == 0.0 {
                0.0
            } else {
                rect.size().length() * 0.5
            };
            extent = extent.max(rect.max.to_vec2() + Vec2::splat(outset + rotation));
        }
        // Empty worksheet cells fill the viewport too. Extending display axes
        // never creates source cells or changes the analysis bounds.
        extent = extent
            .max((ui.available_size() - Vec2::new(HEADER_W, HEADER_H)).max(Vec2::ZERO) / self.zoom);
        self.rows.extend_until(extent.y, 1_048_576, |row| {
            if !self.show_hidden && grid.hidden_rows.contains(&row) {
                0.0
            } else {
                grid.layout
                    .row_heights
                    .get(&row)
                    .copied()
                    .unwrap_or(grid.layout.default_row_height)
                    .max(0.0)
                    * POINT_SCALE
            }
        });
        self.cols.extend_until(extent.x, 16_384, |col| {
            if !self.show_hidden && grid.hidden_cols.contains(&col) {
                0.0
            } else {
                column_pixels(
                    grid.layout
                        .column_widths
                        .get(&col)
                        .copied()
                        .unwrap_or(grid.layout.default_col_width),
                    self.digit_width,
                )
            }
        });
        let selected_bounds = merge_at(grid, *selected_row, *selected_col).unwrap_or(Bounds {
            top: *selected_row,
            left: *selected_col,
            bottom: *selected_row,
            right: *selected_col,
        });
        if grid.layout.chart_sheet {
            let (rect, response) =
                ui.allocate_exact_size(ui.available_size().max(Vec2::splat(1.0)), Sense::click());
            let painter = ui.painter_at(rect);
            for object in &grid.layout.drawings {
                self.drawings
                    .paint_with_fonts(&painter, rect, object, self.zoom, &|run| {
                        self.fonts.family(&drawing_text_style(run))
                    });
            }
            response.context_menu(|ui| {
                self.controls(ui, page_key, grid, (&mut *selected_row, &mut *selected_col));
            });
            return;
        }
        let regions = table_regions(tables, self.regions);
        let available_height = ui.available_height().max(1.0);
        let z = self.zoom;
        let full = Vec2::new(
            HEADER_W + self.cols.total() * z,
            HEADER_H + self.rows.total() * z,
        );
        let scroll_id = ui.make_persistent_id(("worksheet-canvas", page_key));
        let mut scroll = egui::ScrollArea::both()
            .id_salt(scroll_id)
            .auto_shrink([false, false])
            .max_height(available_height);
        if self.scroll_to_selection {
            let (x, _) = self.cols.interval(selected_bounds.left);
            let (y, _) = self.rows.interval(selected_bounds.top);
            let freeze_x = self.cols.offset_after(grid.layout.freeze_cols) * z;
            let freeze_y = self.rows.offset_after(grid.layout.freeze_rows) * z;
            scroll = scroll.scroll_offset(Vec2::new(
                if selected_bounds.left <= grid.layout.freeze_cols {
                    0.0
                } else {
                    (x * z - freeze_x - 30.0).max(0.0)
                },
                if selected_bounds.top <= grid.layout.freeze_rows {
                    0.0
                } else {
                    (y * z - freeze_y - 30.0).max(0.0)
                },
            ));
            self.scroll_to_selection = false;
        }
        scroll.show_viewport(ui, |ui, viewport| {
            let (canvas, response) =
                ui.allocate_exact_size(full.max(ui.available_size()), Sense::click());
            let visible = ui.clip_rect().intersect(canvas);
            let painter = ui.painter_at(visible);
            painter.rect_filled(visible, 0.0, Color32::WHITE);
            let fx = (self.cols.offset_after(grid.layout.freeze_cols) * z)
                .min((visible.width() - HEADER_W - 35.0).max(0.0));
            let fy = (self.rows.offset_after(grid.layout.freeze_rows) * z)
                .min((visible.height() - HEADER_H - 35.0).max(0.0));
            let freeze = Vec2::new(fx, fy);
            let body = Rect::from_min_max(visible.min + Vec2::new(HEADER_W, HEADER_H), visible.max);
            let bands = [(false, false), (true, false), (false, true), (true, true)];
            for (frozen_col, frozen_row) in bands {
                if (frozen_col && fx == 0.0) || (frozen_row && fy == 0.0) {
                    continue;
                }
                let clip = Rect::from_min_max(
                    Pos2::new(
                        if frozen_col {
                            body.left()
                        } else {
                            body.left() + fx
                        },
                        if frozen_row {
                            body.top()
                        } else {
                            body.top() + fy
                        },
                    ),
                    Pos2::new(
                        if frozen_col {
                            body.left() + fx
                        } else {
                            body.right()
                        },
                        if frozen_row {
                            body.top() + fy
                        } else {
                            body.bottom()
                        },
                    ),
                );
                if !clip.is_positive() {
                    continue;
                }
                let translate = Vec2::new(
                    if frozen_col { viewport.min.x } else { 0.0 },
                    if frozen_row { viewport.min.y } else { 0.0 },
                );
                let origin = canvas.min + Vec2::new(HEADER_W, HEADER_H) + translate;
                let (r0, r1) = if frozen_row {
                    (1, grid.layout.freeze_rows.min(self.rows.count()))
                } else {
                    self.rows
                        .visible((clip.top() - origin.y) / z, (clip.bottom() - origin.y) / z)
                };
                let (c0, c1) = if frozen_col {
                    (1, grid.layout.freeze_cols.min(self.cols.count()))
                } else {
                    self.cols
                        .visible((clip.left() - origin.x) / z, (clip.right() - origin.x) / z)
                };
                let first_row = if frozen_row {
                    r0
                } else {
                    r0.max(grid.layout.freeze_rows + 1)
                };
                let first_col = if frozen_col {
                    c0
                } else {
                    c0.max(grid.layout.freeze_cols + 1)
                };
                if first_row > r1 || first_col > c1 {
                    continue;
                }
                let bounds = Bounds {
                    top: first_row,
                    left: first_col,
                    bottom: r1,
                    right: c1,
                };
                let merges: Vec<_> = grid
                    .merges
                    .iter()
                    .filter(|m| m.overlaps(bounds))
                    .copied()
                    .collect();
                let p = painter.with_clip_rect(clip);
                // Backgrounds and lines first; text overflow is painted after adjacent empty cells.
                let mut items = Vec::new();
                for row in first_row..=r1 {
                    if self.rows.size(row) == 0.0 {
                        continue;
                    }
                    for col in first_col..=c1 {
                        if self.cols.size(col) == 0.0 || merges.iter().any(|m| m.contains(row, col))
                        {
                            continue;
                        }
                        items.push(Bounds {
                            top: row,
                            left: col,
                            bottom: row,
                            right: col,
                        });
                    }
                }
                items.extend(merges);
                for b in &items {
                    let rect = self.cell_rect(*b, origin, z);
                    self.paint_cell_background(&p, grid, *b, rect, z);
                    if let Some(appearance) = self.conditional.cells.get(&(b.top, b.left)) {
                        paint_conditional_visuals(&p, rect, appearance, z);
                    }
                }
                if self.cell_types {
                    for b in &items {
                        if let Some(cell) = self
                            .cells
                            .get(&(b.top, b.left))
                            .and_then(|&i| grid.cells.get(i))
                        {
                            paint_cell_type(&p, cell, self.cell_rect(*b, origin, z), z);
                        }
                    }
                }
                for region in &regions {
                    if region.bounds.overlaps(bounds) {
                        let rect = self.cell_rect(region.bounds, origin, z);
                        if rect.is_positive() {
                            p.rect_filled(rect, 0.0, region.role.fill());
                        }
                    }
                }
                for b in &items {
                    let rect = self.cell_rect(*b, origin, z);
                    self.paint_cell_text(&p, grid, *b, rect, origin, z);
                }
                for object in &grid.layout.drawings {
                    let rect = self.drawing_rect(&object.anchor, origin, z);
                    // Rotation may extend past the anchor; the painter clips each frozen pane.
                    let radius = rect.size().length() / 2.0 + object.visual_outset(rect.size(), z);
                    if Rect::from_center_size(rect.center(), Vec2::splat(radius * 2.0))
                        .intersects(clip)
                    {
                        self.drawings.paint_with_fonts(&p, rect, object, z, &|run| {
                            self.fonts.family(&drawing_text_style(run))
                        });
                    }
                }
                for region in &regions {
                    if region.bounds.overlaps(bounds) {
                        let rect = self.cell_rect(region.bounds, origin, z).shrink(1.0);
                        if rect.is_positive() {
                            p.rect_stroke(
                                rect,
                                0.0,
                                Stroke::new(2.0_f32, region.role.color()),
                                egui::StrokeKind::Inside,
                            );
                        }
                    }
                }
                if selected_bounds.overlaps(bounds) {
                    p.rect_stroke(
                        self.cell_rect(selected_bounds, origin, z),
                        0.0,
                        Stroke::new(2.0_f32, GREEN),
                        egui::StrokeKind::Inside,
                    );
                }
            }
            self.paint_headers(
                &painter,
                grid,
                canvas,
                visible,
                viewport.min,
                freeze,
                z,
                *selected_row,
                *selected_col,
            );
            if (response.clicked() || response.secondary_clicked())
                && let Some(pos) = response.interact_pointer_pos()
                && pos.x > body.left()
                && pos.y > body.top()
            {
                let x = if pos.x < body.left() + fx {
                    pos.x - body.left()
                } else {
                    pos.x - (canvas.left() + HEADER_W)
                };
                let y = if pos.y < body.top() + fy {
                    pos.y - body.top()
                } else {
                    pos.y - (canvas.top() + HEADER_H)
                };
                let row = self.rows.at(y / z);
                let col = self.cols.at(x / z);
                let merged = merge_at(grid, row, col);
                *selected_row = merged.map_or(row, |b| b.top);
                *selected_col = merged.map_or(col, |b| b.left);
            }
            if response.hovered()
                && let Some(pos) = response.hover_pos()
                && pos.x > body.left()
                && pos.y > body.top()
            {
                let x = if pos.x < body.left() + fx {
                    pos.x - body.left()
                } else {
                    pos.x - (canvas.left() + HEADER_W)
                };
                let y = if pos.y < body.top() + fy {
                    pos.y - body.top()
                } else {
                    pos.y - (canvas.top() + HEADER_H)
                };
                let row = self.rows.at(y / z);
                let col = self.cols.at(x / z);
                let b = merge_at(grid, row, col).unwrap_or(Bounds {
                    top: row,
                    left: col,
                    bottom: row,
                    right: col,
                });
                if let Some(cell) = self.cell(grid, b.top, b.left) {
                    let classification = regions
                        .iter()
                        .filter(|r| r.bounds.contains(b.top, b.left))
                        .map(|r| {
                            format!(
                                "\n{} · {} {}:{}",
                                r.table_name,
                                r.role.label(),
                                address(r.bounds.top, r.bounds.left),
                                address(r.bounds.bottom, r.bounds.right)
                            )
                        })
                        .collect::<String>();
                    let cell_type = if self.cell_types {
                        format!(
                            "\n셀 타입: {}{}",
                            cell_type_label(cell),
                            if cell.formula.is_some() {
                                " · 수식"
                            } else {
                                ""
                            }
                        )
                    } else {
                        String::new()
                    };
                    response.clone().on_hover_text(format!(
                        "{}\n{}{}{}{}",
                        address(b.top, b.left),
                        number_format::display_value(cell, grid.layout.date1904),
                        cell.formula
                            .as_ref()
                            .map(|f| format!("\n={f}"))
                            .unwrap_or_default(),
                        cell_type,
                        classification,
                    ));
                }
            }
            response.context_menu(|ui| {
                self.controls(ui, page_key, grid, (&mut *selected_row, &mut *selected_col));
            });
        });
        self.previous_selection = (*selected_row, *selected_col);
    }

    fn rebuild_axes(&mut self, grid: &Grid) {
        let hidden_rows: HashSet<_> = grid.hidden_rows.iter().copied().collect();
        let hidden_cols: HashSet<_> = grid.hidden_cols.iter().copied().collect();
        let (drawing_rows, drawing_cols) = drawing_extent(grid, self.digit_width);
        let conditional_rows = grid
            .layout
            .conditional_formats
            .iter()
            .flat_map(|r| &r.ranges)
            .map(|b| b.bottom)
            .max()
            .unwrap_or(0);
        let conditional_cols = grid
            .layout
            .conditional_formats
            .iter()
            .flat_map(|r| &r.ranges)
            .map(|b| b.right)
            .max()
            .unwrap_or(0);
        self.rows = Axis::new(
            grid.rows
                .max(40)
                .max(self.rows.count())
                .max(drawing_rows)
                .max(conditional_rows)
                .min(1_048_576),
            |row| {
                if !self.show_hidden && hidden_rows.contains(&row) {
                    0.0
                } else {
                    grid.layout
                        .row_heights
                        .get(&row)
                        .copied()
                        .unwrap_or(grid.layout.default_row_height)
                        .max(0.0)
                        * POINT_SCALE
                }
            },
        );
        self.cols = Axis::new(
            grid.cols
                .max(16)
                .max(self.cols.count())
                .max(drawing_cols)
                .max(conditional_cols)
                .min(16_384),
            |col| {
                if !self.show_hidden && hidden_cols.contains(&col) {
                    0.0
                } else {
                    column_pixels(
                        grid.layout
                            .column_widths
                            .get(&col)
                            .copied()
                            .unwrap_or(grid.layout.default_col_width),
                        self.digit_width,
                    )
                }
            },
        );
    }
    fn drawing_rect(&self, anchor: &crate::drawings::DrawingAnchor, origin: Pos2, z: f32) -> Rect {
        use crate::drawings::DrawingAnchor;
        let emu = |v: f64| (v / 12700.0) as f32 * POINT_SCALE;
        let marker = |m: &crate::drawings::Marker| {
            Vec2::new(
                self.cols.interval(m.col).0 + emu(m.col_offset_emu),
                self.rows.interval(m.row).0 + emu(m.row_offset_emu),
            )
        };
        match anchor {
            DrawingAnchor::TwoCell { from, to } => {
                Rect::from_two_pos(origin + marker(from) * z, origin + marker(to) * z)
            }
            DrawingAnchor::OneCell {
                from,
                width_emu,
                height_emu,
            } => Rect::from_min_size(
                origin + marker(from) * z,
                Vec2::new(emu(*width_emu), emu(*height_emu)) * z,
            ),
            DrawingAnchor::Absolute {
                x_emu,
                y_emu,
                width_emu,
                height_emu,
            } => Rect::from_min_size(
                origin + Vec2::new(emu(*x_emu), emu(*y_emu)) * z,
                Vec2::new(emu(*width_emu), emu(*height_emu)) * z,
            ),
        }
    }
    fn cell<'a>(&'a self, grid: &'a Grid, row: u32, col: u32) -> Option<&'a Cell> {
        self.display_cells
            .get(&(row, col))
            .or_else(|| self.cells.get(&(row, col)).and_then(|&i| grid.cells.get(i)))
    }
    fn style<'a>(&'a self, grid: &'a Grid, row: u32, col: u32) -> &'a CellStyle {
        self.cell(grid, row, col)
            .map(|c| &c.style)
            .or_else(|| grid.layout.row_styles.get(&row))
            .or_else(|| grid.layout.column_styles.get(&col))
            .unwrap_or(&grid.layout.default_style)
    }
    fn cell_rect(&self, b: Bounds, origin: Pos2, z: f32) -> Rect {
        let (x, _) = self.cols.interval(b.left);
        let (y, _) = self.rows.interval(b.top);
        Rect::from_min_max(
            origin + Vec2::new(x, y) * z,
            origin
                + Vec2::new(
                    self.cols.offset_after(b.right),
                    self.rows.offset_after(b.bottom),
                ) * z,
        )
    }
    fn paint_cell_background(&self, p: &egui::Painter, grid: &Grid, b: Bounds, rect: Rect, z: f32) {
        let style = self.style(grid, b.top, b.left);
        if style.fill.is_some() && (style.fill_pattern == "solid" || style.fill_pattern == "none") {
            if let Some(color) = parse_color(style.fill.as_deref()) {
                p.rect_filled(rect, 0.0, color);
            }
        } else if style.fill_pattern != "none" && !style.fill_pattern.is_empty() {
            pattern_fill(p, rect, style, z);
        }
        if grid.layout.show_grid_lines && style.fill.is_none() {
            p.rect_stroke(
                rect,
                0.0,
                Stroke::new(0.5_f32, GRID),
                egui::StrokeKind::Inside,
            );
        }
        borders(p, rect, &style.borders, z);
        if b.bottom > b.top || b.right > b.left {
            let (base_x, _) = self.cols.interval(b.left);
            let (base_y, _) = self.rows.interval(b.top);
            let (first_col, last_col) = self.cols.visible(
                base_x + (p.clip_rect().left() - rect.left()) / z,
                base_x + (p.clip_rect().right() - rect.left()) / z,
            );
            let (first_row, last_row) = self.rows.visible(
                base_y + (p.clip_rect().top() - rect.top()) / z,
                base_y + (p.clip_rect().bottom() - rect.top()) / z,
            );
            for col in b.left.max(first_col)..=b.right.min(last_col) {
                let (x, w) = self.cols.interval(col);
                let (base, _) = self.cols.interval(b.left);
                let left = rect.left() + (x - base) * z;
                let right = left + w * z;
                if let Some(c) = self.cell(grid, b.top, col) {
                    border_line(
                        p,
                        [Pos2::new(left, rect.top()), Pos2::new(right, rect.top())],
                        &c.style.borders.top,
                        z,
                    );
                }
                if let Some(c) = self.cell(grid, b.bottom, col) {
                    border_line(
                        p,
                        [
                            Pos2::new(left, rect.bottom()),
                            Pos2::new(right, rect.bottom()),
                        ],
                        &c.style.borders.bottom,
                        z,
                    );
                }
            }
            for row in b.top.max(first_row)..=b.bottom.min(last_row) {
                let (y, h) = self.rows.interval(row);
                let (base, _) = self.rows.interval(b.top);
                let top = rect.top() + (y - base) * z;
                let bottom = top + h * z;
                if let Some(c) = self.cell(grid, row, b.left) {
                    border_line(
                        p,
                        [Pos2::new(rect.left(), top), Pos2::new(rect.left(), bottom)],
                        &c.style.borders.left,
                        z,
                    );
                }
                if let Some(c) = self.cell(grid, row, b.right) {
                    border_line(
                        p,
                        [
                            Pos2::new(rect.right(), top),
                            Pos2::new(rect.right(), bottom),
                        ],
                        &c.style.borders.right,
                        z,
                    );
                }
            }
        }
    }
    fn paint_cell_text(
        &self,
        p: &egui::Painter,
        grid: &Grid,
        b: Bounds,
        rect: Rect,
        origin: Pos2,
        z: f32,
    ) {
        let Some(cell) = self.cell(grid, b.top, b.left) else {
            return;
        };
        let style = &cell.style;
        let conditional = self.conditional.cells.get(&(b.top, b.left));
        if conditional.is_some_and(|c| c.hide_value) {
            return;
        }
        let mut text = number_format::display_value(cell, grid.layout.date1904);
        if text.is_empty() {
            return;
        }
        let format_color = number_format::color_override(cell);
        let color = parse_color(
            conditional
                .and_then(|c| c.style.font_color.as_deref())
                .or(format_color.as_deref())
                .or(style.font_color.as_deref()),
        )
        .unwrap_or(Color32::from_rgb(24, 24, 24));
        let horizontal = match style.horizontal.as_str() {
            "center" | "centerContinuous" => Align::Center,
            "right" => Align::RIGHT,
            "general" if matches!(cell.kind, CellKind::Number | CellKind::Date) => Align::RIGHT,
            "general" if cell.kind == CellKind::Boolean => Align::Center,
            _ => Align::LEFT,
        };
        let pad = 3.0 * z;
        let icon_width = if conditional.is_some_and(|c| c.icon.is_some()) {
            18.0 * z
        } else {
            0.0
        };
        let indent = style.indent as f32 * 9.0 * z;
        let rect = Rect::from_min_max(rect.min + Vec2::new(icon_width, 0.0), rect.max);
        let mut clip = rect.shrink2(Vec2::new(1.0, 0.5));
        // Excel lets unwrapped text flow across blank neighbors, but never across occupied cells.
        if b.left == b.right
            && b.top == b.bottom
            && !style.wrap_text
            && !style.shrink_to_fit
            && style.text_rotation == 0
            && cell.kind == CellKind::Text
            && horizontal == Align::LEFT
        {
            let mut last = b.right;
            while last < self.cols.count() && last < b.right + 64 {
                let next = last + 1;
                if merge_at(grid, b.top, next).is_some()
                    || self.cell(grid, b.top, next).is_some_and(|c| {
                        !c.value.is_empty() || c.formula.is_some() || c.style.fill.is_some()
                    })
                {
                    break;
                }
                last = next;
                if origin.x + self.cols.offset_after(last) * z >= p.clip_rect().right() {
                    break;
                }
            }
            clip.max.x = origin.x + self.cols.offset_after(last) * z - 1.0;
        }
        let family = self.fonts.family(style);
        let size = style.font_size.clamp(1.0, 409.0) * POINT_SCALE * z;
        let mut font = FontId::new(size, family);
        let mut max_width = if style.wrap_text {
            (rect.width() - pad * 2.0 - indent).max(1.0)
        } else {
            f32::INFINITY
        };
        if style.text_rotation == 255 {
            text = text
                .chars()
                .filter(|c| *c != '\n')
                .map(|c| c.to_string())
                .collect::<Vec<_>>()
                .join("\n");
            max_width = f32::INFINITY;
        }
        let make_job = |font: FontId, text: String| {
            let mut job = egui::text::LayoutJob::simple(text, font, color, max_width);
            job.halign = horizontal;
            job.justify = style.horizontal == "justify" || style.horizontal == "distributed";
            job.sections[0].format.italics = style.italic && !self.fonts.has_italic(style);
            job.sections[0].format.underline =
                if style.underline != "none" && !style.underline.is_empty() {
                    Stroke::new((z * 0.8).max(0.5), color)
                } else {
                    Stroke::NONE
                };
            job.sections[0].format.strikethrough = if style.strike {
                Stroke::new((z * 0.8).max(0.5), color)
            } else {
                Stroke::NONE
            };
            job
        };
        let mut galley = p.layout_job(make_job(font.clone(), text.clone()));
        let inner_width = (rect.width() - pad * 2.0 - indent).max(1.0);
        if style.shrink_to_fit && !style.wrap_text && galley.size().x > inner_width {
            font.size = (font.size * inner_width / galley.size().x).max(POINT_SCALE * z);
            galley = p.layout_job(make_job(font, text.clone()));
        } else if matches!(cell.kind, CellKind::Number | CellKind::Date)
            && !style.wrap_text
            && style.text_rotation == 0
            && galley.size().x > inner_width
        {
            let count = (inner_width / (size * 0.55)).floor().max(1.0) as usize;
            text = "#".repeat(count.min(80));
            galley = p.layout_job(make_job(font, text));
        }
        let angle = match style.text_rotation {
            1..=90 => -(style.text_rotation as f32).to_radians(),
            91..=180 => (style.text_rotation as f32 - 90.0).to_radians(),
            _ => 0.0,
        };
        // Center/right-aligned galleys have a negative local x origin. Account for the
        // actual bounds before rotating, rather than applying alignment a second time.
        let (sin, cos) = angle.sin_cos();
        let rotate =
            |point: Pos2| Pos2::new(point.x * cos - point.y * sin, point.x * sin + point.y * cos);
        let corners = [
            galley.rect.left_top(),
            galley.rect.right_top(),
            galley.rect.left_bottom(),
            galley.rect.right_bottom(),
        ]
        .map(rotate);
        let min = corners
            .iter()
            .fold(Pos2::new(f32::INFINITY, f32::INFINITY), |a, b| {
                Pos2::new(a.x.min(b.x), a.y.min(b.y))
            });
        let max = corners
            .iter()
            .fold(Pos2::new(f32::NEG_INFINITY, f32::NEG_INFINITY), |a, b| {
                Pos2::new(a.x.max(b.x), a.y.max(b.y))
            });
        let rotated_size = max - min;
        let left = match horizontal {
            Align::Center => rect.center().x - rotated_size.x / 2.0,
            Align::RIGHT => rect.right() - pad - indent - rotated_size.x,
            Align::LEFT => rect.left() + pad + indent,
        };
        let top = match style.vertical.as_str() {
            "center" | "justify" | "distributed" => rect.center().y - rotated_size.y / 2.0,
            "top" => rect.top() + pad,
            _ => rect.bottom() - pad - rotated_size.y,
        };
        p.with_clip_rect(clip.intersect(p.clip_rect())).add(
            egui::epaint::TextShape::new(Pos2::new(left, top) - min.to_vec2(), galley, color)
                .with_angle(angle),
        );
    }
    #[allow(clippy::too_many_arguments)]
    fn paint_headers(
        &self,
        p: &egui::Painter,
        grid: &Grid,
        canvas: Rect,
        visible: Rect,
        scroll: Pos2,
        freeze: Vec2,
        z: f32,
        row: u32,
        col: u32,
    ) {
        let top = Rect::from_min_max(
            visible.min,
            Pos2::new(visible.right(), visible.top() + HEADER_H),
        );
        let left = Rect::from_min_max(
            visible.min,
            Pos2::new(visible.left() + HEADER_W, visible.bottom()),
        );
        p.rect_filled(top, 0.0, HEADER);
        p.rect_filled(left, 0.0, HEADER);
        for frozen in [false, true] {
            let start = if frozen {
                1
            } else {
                grid.layout.freeze_cols + 1
            };
            let (c0, c1) = if frozen {
                (1, grid.layout.freeze_cols.min(self.cols.count()))
            } else {
                self.cols
                    .visible(scroll.x / z, (scroll.x + visible.width()) / z)
            };
            let cp = p.with_clip_rect(Rect::from_min_max(
                Pos2::new(
                    visible.left() + HEADER_W + if frozen { 0.0 } else { freeze.x },
                    visible.top(),
                ),
                Pos2::new(
                    if frozen {
                        visible.left() + HEADER_W + freeze.x
                    } else {
                        visible.right()
                    },
                    visible.top() + HEADER_H,
                ),
            ));
            for c in c0.max(start)..=c1 {
                let (x, w) = self.cols.interval(c);
                if w == 0.0 {
                    continue;
                }
                let r = Rect::from_min_size(
                    Pos2::new(
                        canvas.left() + HEADER_W + x * z + if frozen { scroll.x } else { 0.0 },
                        visible.top(),
                    ),
                    Vec2::new(w * z, HEADER_H),
                );
                if c == col {
                    cp.rect_filled(r, 0.0, Color32::from_rgb(222, 243, 234));
                }
                cp.rect_stroke(r, 0.0, Stroke::new(0.5_f32, GRID), egui::StrokeKind::Inside);
                cp.text(
                    r.center(),
                    Align2::CENTER_CENTER,
                    column_name(c),
                    FontId::proportional(11.5),
                    if c == col {
                        GREEN
                    } else {
                        Color32::from_gray(95)
                    },
                );
            }
            let start = if frozen {
                1
            } else {
                grid.layout.freeze_rows + 1
            };
            let (r0, r1) = if frozen {
                (1, grid.layout.freeze_rows.min(self.rows.count()))
            } else {
                self.rows
                    .visible(scroll.y / z, (scroll.y + visible.height()) / z)
            };
            let rp = p.with_clip_rect(Rect::from_min_max(
                Pos2::new(
                    visible.left(),
                    visible.top() + HEADER_H + if frozen { 0.0 } else { freeze.y },
                ),
                Pos2::new(
                    visible.left() + HEADER_W,
                    if frozen {
                        visible.top() + HEADER_H + freeze.y
                    } else {
                        visible.bottom()
                    },
                ),
            ));
            for r in r0.max(start)..=r1 {
                let (y, h) = self.rows.interval(r);
                if h == 0.0 {
                    continue;
                }
                let rect = Rect::from_min_size(
                    Pos2::new(
                        visible.left(),
                        canvas.top() + HEADER_H + y * z + if frozen { scroll.y } else { 0.0 },
                    ),
                    Vec2::new(HEADER_W, h * z),
                );
                if r == row {
                    rp.rect_filled(rect, 0.0, Color32::from_rgb(222, 243, 234));
                }
                rp.rect_stroke(
                    rect,
                    0.0,
                    Stroke::new(0.5_f32, GRID),
                    egui::StrokeKind::Inside,
                );
                rp.text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    r.to_string(),
                    FontId::proportional(11.0),
                    if r == row {
                        GREEN
                    } else {
                        Color32::from_gray(95)
                    },
                );
            }
        }
        p.rect_filled(
            Rect::from_min_size(visible.min, Vec2::new(HEADER_W, HEADER_H)),
            0.0,
            HEADER,
        );
        if freeze.x > 0.0 {
            p.line_segment(
                [
                    visible.min + Vec2::new(HEADER_W + freeze.x, HEADER_H),
                    Pos2::new(visible.left() + HEADER_W + freeze.x, visible.bottom()),
                ],
                Stroke::new(1.5_f32, Color32::from_gray(150)),
            );
        }
        if freeze.y > 0.0 {
            p.line_segment(
                [
                    visible.min + Vec2::new(HEADER_W, HEADER_H + freeze.y),
                    Pos2::new(visible.right(), visible.top() + HEADER_H + freeze.y),
                ],
                Stroke::new(1.5_f32, Color32::from_gray(150)),
            );
        }
    }
}

#[derive(Default)]
struct Axis {
    offsets: Vec<f32>,
}
impl Axis {
    fn extend_until(&mut self, end: f32, limit: u32, size: impl Fn(u32) -> f32) {
        while self.total() < end && self.count() < limit {
            let next = size(self.count() + 1).max(0.0);
            self.offsets.push(self.total() + next);
        }
    }
    fn new(count: u32, size: impl Fn(u32) -> f32) -> Self {
        let mut offsets = Vec::with_capacity(count as usize + 1);
        offsets.push(0.0);
        for n in 1..=count {
            offsets.push(offsets.last().copied().unwrap_or(0.0) + size(n).max(0.0));
        }
        Self { offsets }
    }
    fn count(&self) -> u32 {
        self.offsets.len().saturating_sub(1) as u32
    }
    fn total(&self) -> f32 {
        *self.offsets.last().unwrap_or(&0.0)
    }
    fn offset_after(&self, index: u32) -> f32 {
        self.offsets
            .get(index as usize)
            .copied()
            .unwrap_or_else(|| self.total())
    }
    fn interval(&self, index: u32) -> (f32, f32) {
        let start = self.offset_after(index.saturating_sub(1));
        (start, (self.offset_after(index) - start).max(0.0))
    }
    fn size(&self, index: u32) -> f32 {
        self.interval(index).1
    }
    fn at(&self, position: f32) -> u32 {
        self.offsets
            .partition_point(|&x| x <= position.max(0.0))
            .clamp(1, self.count().max(1) as usize) as u32
    }
    fn visible(&self, min: f32, max: f32) -> (u32, u32) {
        (self.at(min), self.at(max).min(self.count()))
    }
}
fn column_pixels(width: f32, digit_width: f32) -> f32 {
    // OOXML stores a padded character width; adding padding again makes every column too wide.
    // ECMA-376 / Microsoft Column.Width conversion using the Normal style's maximum digit width.
    if width <= 0.0 || !width.is_finite() {
        return 0.0;
    }
    let digit_width = digit_width.max(1.0);
    (((256.0 * width + (128.0 / digit_width).floor()) / 256.0) * digit_width).floor()
}

fn merge_at(grid: &Grid, row: u32, col: u32) -> Option<Bounds> {
    grid.merges.iter().find(|m| m.contains(row, col)).copied()
}
fn column_name(mut n: u32) -> String {
    let mut s = Vec::new();
    while n > 0 {
        n -= 1;
        s.push((b'A' + (n % 26) as u8) as char);
        n /= 26;
    }
    s.iter().rev().collect()
}
fn address(row: u32, col: u32) -> String {
    format!("{}{row}", column_name(col))
}
fn parse_color(value: Option<&str>) -> Option<Color32> {
    let s = value?.trim_start_matches('#');
    let s = if s.len() == 8 { &s[2..] } else { s };
    if s.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(s, 16).ok()?;
    Some(Color32::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8))
}
fn borders(p: &egui::Painter, r: Rect, b: &CellBorders, z: f32) {
    border_line(p, [r.left_top(), r.right_top()], &b.top, z);
    border_line(p, [r.left_bottom(), r.right_bottom()], &b.bottom, z);
    border_line(p, [r.left_top(), r.left_bottom()], &b.left, z);
    border_line(p, [r.right_top(), r.right_bottom()], &b.right, z);
    if b.diagonal_up {
        border_line(p, [r.left_bottom(), r.right_top()], &b.diagonal, z);
    }
    if b.diagonal_down {
        border_line(p, [r.left_top(), r.right_bottom()], &b.diagonal, z);
    }
}
fn border_line(p: &egui::Painter, line: [Pos2; 2], side: &BorderSide, z: f32) {
    if side.style.is_empty() || side.style == "none" {
        return;
    }
    let Some(line) = clipped_line(line, p.clip_rect().expand(4.0 * z)) else {
        return;
    };
    let color = parse_color(side.color.as_deref()).unwrap_or(Color32::BLACK);
    let width = match side.style.as_str() {
        "hair" => 0.5,
        "medium" | "mediumDashed" | "mediumDashDot" | "mediumDashDotDot" => 2.0,
        "thick" => 3.0,
        _ => 1.0,
    } * z;
    if side.style == "double" {
        let delta = line[1] - line[0];
        let normal = Vec2::new(-delta.y, delta.x).normalized() * 1.5 * z;
        p.line_segment([line[0] + normal, line[1] + normal], Stroke::new(z, color));
        p.line_segment([line[0] - normal, line[1] - normal], Stroke::new(z, color));
    } else if side.style.to_ascii_lowercase().contains("dash") || side.style == "dotted" {
        let delta = line[1] - line[0];
        let length = delta.length();
        let direction = delta.normalized();
        let dash = if side.style == "dotted" { z } else { 5.0 * z };
        let gap = 3.0 * z;
        let mut x = 0.0;
        while x < length {
            p.line_segment(
                [
                    line[0] + direction * x,
                    line[0] + direction * (x + dash).min(length),
                ],
                Stroke::new(width, color),
            );
            x += dash + gap;
        }
    } else {
        p.line_segment(line, Stroke::new(width, color));
    }
}
fn clipped_line(line: [Pos2; 2], r: Rect) -> Option<[Pos2; 2]> {
    let delta = line[1] - line[0];
    let mut low = 0.0_f32;
    let mut high = 1.0_f32;
    for (p, q) in [
        (-delta.x, line[0].x - r.left()),
        (delta.x, r.right() - line[0].x),
        (-delta.y, line[0].y - r.top()),
        (delta.y, r.bottom() - line[0].y),
    ] {
        if p.abs() < f32::EPSILON {
            if q < 0.0 {
                return None;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                low = low.max(t);
            } else {
                high = high.min(t);
            }
        }
    }
    if low > high {
        None
    } else {
        Some([line[0] + delta * low, line[0] + delta * high])
    }
}
fn pattern_fill(p: &egui::Painter, r: Rect, s: &CellStyle, z: f32) {
    let bg = parse_color(s.fill_background.as_deref()).unwrap_or(Color32::WHITE);
    let fg = parse_color(s.fill.as_deref()).unwrap_or(Color32::from_gray(160));
    let p = p.with_clip_rect(r.intersect(p.clip_rect()));
    p.rect_filled(r, 0.0, bg);
    let visible = r.intersect(p.clip_rect());
    if !visible.is_positive() {
        return;
    }
    let pattern = s.fill_pattern.to_ascii_lowercase();
    let step = if pattern.starts_with("dark") {
        4.0
    } else {
        8.0
    } * z;
    let stroke = Stroke::new(
        if pattern.starts_with("dark") {
            1.5 * z
        } else {
            z
        },
        fg,
    );
    let horizontal = pattern.contains("horizontal") || pattern.contains("grid");
    let vertical = pattern.contains("vertical") || pattern.contains("grid");
    if horizontal {
        let mut y = r.top() + ((visible.top() - r.top()) / step).floor() * step;
        while y <= visible.bottom() {
            p.line_segment(
                [Pos2::new(visible.left(), y), Pos2::new(visible.right(), y)],
                stroke,
            );
            y += step;
        }
    }
    if vertical {
        let mut x = r.left() + ((visible.left() - r.left()) / step).floor() * step;
        while x <= visible.right() {
            p.line_segment(
                [Pos2::new(x, visible.top()), Pos2::new(x, visible.bottom())],
                stroke,
            );
            x += step;
        }
    }
    let down = pattern.contains("down") || pattern.contains("trellis");
    let up = pattern.contains("up") || pattern.contains("trellis");
    for slope in [-1.0_f32, 1.0] {
        if (slope < 0.0 && !up) || (slope > 0.0 && !down) {
            continue;
        }
        // Lines y - slope*x = constant stay anchored to the cell while scrolling.
        let corners = [
            visible.left_top(),
            visible.right_top(),
            visible.left_bottom(),
            visible.right_bottom(),
        ];
        let values = corners.map(|v| (v.y - r.top()) - slope * (v.x - r.left()));
        let start = values.into_iter().fold(f32::INFINITY, f32::min);
        let end = values.into_iter().fold(f32::NEG_INFINITY, f32::max);
        let mut intercept = (start / step).floor() * step;
        while intercept <= end {
            let line = [
                Pos2::new(
                    visible.left(),
                    r.top() + slope * (visible.left() - r.left()) + intercept,
                ),
                Pos2::new(
                    visible.right(),
                    r.top() + slope * (visible.right() - r.left()) + intercept,
                ),
            ];
            if let Some(line) = clipped_line(line, visible) {
                p.line_segment(line, stroke);
            }
            intercept += step;
        }
    }
    if !horizontal && !vertical && !down && !up {
        let step = match pattern.as_str() {
            "darkgray" => 2.0,
            "mediumgray" => 3.0,
            "lightgray" => 4.0,
            "gray125" => 6.0,
            "gray0625" => 8.0,
            _ => 6.0,
        } * z;
        let mut row = ((visible.top() - r.top()) / step).floor() as i32;
        let mut y = r.top() + row as f32 * step;
        while y <= visible.bottom() {
            let shift = if row % 2 == 0 { 0.0 } else { step / 2.0 };
            let mut x = r.left() + ((visible.left() - r.left()) / step).floor() * step + shift;
            while x <= visible.right() {
                p.rect_filled(
                    Rect::from_min_size(Pos2::new(x, y), Vec2::splat(z)),
                    0.0,
                    fg,
                );
                x += step;
            }
            row += 1;
            y += step;
        }
    }
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct FontKey {
    name: String,
    bold: bool,
    italic: bool,
}
#[derive(Clone)]
struct FontFace {
    path: PathBuf,
    index: u32,
    names: HashSet<String>,
    weight: u16,
    italic: bool,
}
struct SourceFonts {
    definitions: egui::FontDefinitions,
    families: HashMap<FontKey, FontFamily>,
    actual_italics: HashSet<FontKey>,
    unavailable: HashSet<FontKey>,
    catalog: Option<Vec<FontFace>>,
    missing: BTreeSet<String>,
    pending: bool,
}
impl SourceFonts {
    fn new(definitions: egui::FontDefinitions) -> Self {
        Self {
            definitions,
            families: HashMap::new(),
            actual_italics: HashSet::new(),
            unavailable: HashSet::new(),
            catalog: None,
            missing: BTreeSet::new(),
            pending: false,
        }
    }
    fn key(s: &CellStyle) -> FontKey {
        FontKey {
            name: s.font_name.clone().unwrap_or_else(|| "Pretendard".into()),
            bold: s.bold,
            italic: s.italic,
        }
    }
    fn family(&self, s: &CellStyle) -> FontFamily {
        if self.pending {
            return fallback_family(s.bold);
        }
        self.families
            .get(&Self::key(s))
            .cloned()
            .unwrap_or_else(|| fallback_family(s.bold))
    }
    fn has_italic(&self, s: &CellStyle) -> bool {
        !self.pending && self.actual_italics.contains(&Self::key(s))
    }
    fn prepare(
        &mut self,
        ctx: &egui::Context,
        grid: &Grid,
        display_cells: &HashMap<(u32, u32), Cell>,
    ) {
        self.missing.clear();
        let mut keys: HashSet<_> = grid.cells.iter().map(|c| Self::key(&c.style)).collect();
        keys.extend(display_cells.values().map(|c| Self::key(&c.style)));
        for object in &grid.layout.drawings {
            drawing_font_keys(object, &mut keys);
        }
        keys.extend(
            grid.layout
                .row_styles
                .values()
                .chain(grid.layout.column_styles.values())
                .map(Self::key),
        );
        keys.insert(Self::key(&grid.layout.default_style));
        if let Some(normal_style) = &grid.layout.normal_style {
            keys.insert(Self::key(normal_style));
        }
        if self.catalog.is_none() {
            self.catalog = Some(font_catalog());
        }
        let mut changed = false;
        for key in keys {
            if self.families.contains_key(&key) {
                if self.unavailable.contains(&key) {
                    self.missing.insert(key.name.clone());
                }
                continue;
            }
            let wanted = normalize(&key.name);
            let target = if key.bold { 700 } else { 400 };
            let face = self
                .catalog
                .as_ref()
                .unwrap()
                .iter()
                .filter(|f| f.names.contains(&wanted))
                .min_by_key(|f| {
                    (i32::from(f.weight) - target).unsigned_abs()
                        + if f.italic == key.italic { 0 } else { 1000 }
                });
            if let Some(face) = face
                && let Ok(data) = std::fs::read(&face.path)
            {
                let name = format!("source-font-{}", self.families.len());
                let mut data = egui::FontData::from_owned(data);
                data.index = face.index;
                self.definitions.font_data.insert(name.clone(), data.into());
                let family = FontFamily::Name(name.clone().into());
                let mut fallback = self
                    .definitions
                    .families
                    .get(&fallback_family(key.bold))
                    .cloned()
                    .unwrap_or_default();
                fallback.insert(0, name);
                self.definitions.families.insert(family.clone(), fallback);
                if face.italic {
                    self.actual_italics.insert(key.clone());
                }
                self.families.insert(key, family);
                changed = true;
            } else {
                self.missing.insert(key.name.clone());
                self.unavailable.insert(key.clone());
                self.families.insert(key.clone(), fallback_family(key.bold));
            }
        }
        if changed {
            ctx.set_fonts(self.definitions.clone());
            ctx.request_repaint();
            self.pending = true;
        }
    }
}
fn fallback_family(bold: bool) -> FontFamily {
    if bold {
        FontFamily::Name("Pretendard SemiBold".into())
    } else {
        FontFamily::Proportional
    }
}
fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_')
        .flat_map(char::to_lowercase)
        .collect()
}
fn font_catalog() -> Vec<FontFace> {
    let mut directories = vec![
        PathBuf::from("/System/Library/Fonts"),
        PathBuf::from("/Library/Fonts"),
        PathBuf::from("/usr/share/fonts"),
        PathBuf::from("C:/Windows/Fonts"),
        PathBuf::from("/Applications/Microsoft Excel.app/Contents/Resources/DFonts"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        directories.push(PathBuf::from(home).join("Library/Fonts"));
    }
    let mut files = vec![];
    while let Some(dir) = directories.pop() {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    directories.push(path);
                } else if path.extension().and_then(|s| s.to_str()).is_some_and(|s| {
                    ["ttf", "otf", "ttc"]
                        .iter()
                        .any(|e| s.eq_ignore_ascii_case(e))
                }) {
                    files.push(path);
                }
            }
        }
    }
    files.sort();
    files.dedup();
    let mut catalog = vec![];
    for path in files {
        let Ok(data) = std::fs::read(&path) else {
            continue;
        };
        for index in 0..ttf_parser::fonts_in_collection(&data).unwrap_or(1) {
            let Ok(face) = ttf_parser::Face::parse(&data, index) else {
                continue;
            };
            let names = face
                .names()
                .into_iter()
                .filter(|n| {
                    [
                        ttf_parser::name_id::FAMILY,
                        ttf_parser::name_id::TYPOGRAPHIC_FAMILY,
                        ttf_parser::name_id::FULL_NAME,
                    ]
                    .contains(&n.name_id)
                })
                .filter_map(|n| n.to_string())
                .map(|s| normalize(&s))
                .collect();
            catalog.push(FontFace {
                path: path.clone(),
                index,
                names,
                weight: face.weight().to_number(),
                italic: face.is_italic(),
            });
        }
    }
    catalog
}

fn drawing_text_style(run: &crate::drawings::TextRun) -> CellStyle {
    CellStyle {
        font_name: run.font_name.clone(),
        font_size: run.size,
        bold: run.bold,
        italic: run.italic,
        ..Default::default()
    }
}
fn drawing_font_keys(object: &crate::drawings::DrawingObject, keys: &mut HashSet<FontKey>) {
    match &object.content {
        crate::drawings::DrawingContent::Shape(shape) => {
            for run in shape.paragraphs.iter().flat_map(|p| &p.runs) {
                keys.insert(SourceFonts::key(&drawing_text_style(run)));
            }
        }
        crate::drawings::DrawingContent::Group { children } => {
            for child in children {
                drawing_font_keys(&child.object, keys);
            }
        }
        _ => {}
    }
}
fn drawing_extent(grid: &Grid, digit_width: f32) -> (u32, u32) {
    use crate::drawings::DrawingAnchor;
    let h = (grid.layout.default_row_height * POINT_SCALE).max(1.0);
    let w = column_pixels(grid.layout.default_col_width, digit_width).max(1.0);
    let extra =
        |v: f64, size: f32| ((v / 12700.0) as f32 * POINT_SCALE / size).ceil().max(0.0) as u32;
    let mut rows = 0;
    let mut cols = 0;
    for object in &grid.layout.drawings {
        let (r, c) = match &object.anchor {
            DrawingAnchor::TwoCell { from, to } => (
                from.row.max(to.row) + extra(to.row_offset_emu, h) + 2,
                from.col.max(to.col) + extra(to.col_offset_emu, w) + 2,
            ),
            DrawingAnchor::OneCell {
                from,
                width_emu,
                height_emu,
            } => (
                from.row
                    .saturating_add(extra(from.row_offset_emu + height_emu, h))
                    .saturating_add(2),
                from.col
                    .saturating_add(extra(from.col_offset_emu + width_emu, w))
                    .saturating_add(2),
            ),
            DrawingAnchor::Absolute {
                x_emu,
                y_emu,
                width_emu,
                height_emu,
            } => (
                extra(y_emu + height_emu, h).saturating_add(2),
                extra(x_emu + width_emu, w).saturating_add(2),
            ),
        };
        rows = rows.max(r);
        cols = cols.max(c);
    }
    (rows.min(1_048_576), cols.min(16_384))
}
fn paint_conditional_visuals(
    p: &egui::Painter,
    rect: Rect,
    cell: &crate::conditional::ConditionalCell,
    z: f32,
) {
    if let Some(bar) = &cell.data_bar {
        let r = rect.shrink2(Vec2::new(2.0 * z, 3.0 * z));
        let x = |v: f32| r.left() + r.width() * v.clamp(0.0, 1.0);
        let (left, right) = (x(bar.start.min(bar.end)), x(bar.start.max(bar.end)));
        let color = parse_color(Some(&bar.color)).unwrap_or(GREEN);
        if right > left && r.height() > 0.0 {
            let area = Rect::from_min_max(Pos2::new(left, r.top()), Pos2::new(right, r.bottom()));
            if bar.gradient {
                let mut mesh = egui::Mesh::default();
                let pale = Color32::from_rgb(
                    (color.r() as f32 * 0.15 + 255.0 * 0.85) as u8,
                    (color.g() as f32 * 0.15 + 255.0 * 0.85) as u8,
                    (color.b() as f32 * 0.15 + 255.0 * 0.85) as u8,
                );
                let (a, b) = if bar.start <= bar.end {
                    (color, pale)
                } else {
                    (pale, color)
                };
                for (pos, color) in [
                    (area.left_top(), a),
                    (area.right_top(), b),
                    (area.right_bottom(), b),
                    (area.left_bottom(), a),
                ] {
                    mesh.colored_vertex(pos, color);
                }
                mesh.add_triangle(0, 1, 2);
                mesh.add_triangle(0, 2, 3);
                p.add(egui::Shape::mesh(mesh));
            } else {
                p.rect_filled(area, 0.0, color);
            }
        }
        if let Some(zero) = bar.zero {
            let x = x(zero);
            p.line_segment(
                [Pos2::new(x, r.top()), Pos2::new(x, r.bottom())],
                Stroke::new(
                    z.max(0.5),
                    parse_color(Some(&bar.axis_color)).unwrap_or(Color32::GRAY),
                ),
            );
        }
    }
    if let Some(icon) = &cell.icon {
        let size = (14.0 * z).min((rect.height() - 2.0 * z).max(1.0));
        crate::conditional_icons::paint(
            p,
            Pos2::new(rect.left() + 9.0 * z, rect.center().y),
            size,
            icon,
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stored_column_width_uses_ooxml_pixel_formula_without_duplicate_padding() {
        assert_eq!(column_pixels(8.7109375, 7.0), 61.0);
        assert_eq!(column_pixels(9.140625, 7.0), 64.0);
        assert_eq!(column_pixels(0.0, 7.0), 0.0);
    }
    #[test]
    fn hidden_axes_keep_source_coordinates_and_skip_zero_width_hits() {
        let axis = Axis::new(4, |n| if n == 2 { 0.0 } else { 20.0 });
        assert_eq!(axis.at(21.0), 3);
        assert_eq!(axis.interval(3), (20.0, 20.0));
        assert_eq!(axis.total(), 60.0);
    }
    #[test]
    fn blank_viewport_cells_remain_reachable_after_visibility_and_font_changes() {
        let grid = Grid {
            rows: 4,
            cols: 3,
            hidden_rows: vec![2],
            hidden_cols: vec![3],
            ..Default::default()
        };
        let original = serde_json::to_value(&grid).unwrap();
        let mut view = SheetView::new(Default::default());
        view.rebuild_axes(&grid);
        view.rows.extend_until(3000.0, 1_048_576, |_| 15.0);
        view.cols.extend_until(5000.0, 16_384, |_| 50.0);
        let selected = (100, 60);
        for show_hidden in [true, false] {
            view.show_hidden = show_hidden;
            view.digit_width = 7.0;
            view.rebuild_axes(&grid);
            let (y, height) = view.rows.interval(selected.0);
            let (x, width) = view.cols.interval(selected.1);
            assert!(height > 0.0 && width > 0.0);
            assert_eq!(view.rows.at(y + height / 2.0), selected.0);
            assert_eq!(view.cols.at(x + width / 2.0), selected.1);
            assert_eq!(view.rows.size(2) > 0.0, show_hidden);
            assert_eq!(view.cols.size(3) > 0.0, show_hidden);
        }
        assert_eq!(serde_json::to_value(&grid).unwrap(), original);
    }
    #[test]
    fn border_segments_are_clipped_before_generating_dashes() {
        let clip = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(100.0, 100.0));
        assert_eq!(
            clipped_line(
                [Pos2::new(-1_000_000.0, 50.0), Pos2::new(1_000_000.0, 50.0)],
                clip
            ),
            Some([Pos2::new(0.0, 50.0), Pos2::new(100.0, 50.0)])
        );
        assert!(clipped_line([Pos2::new(-3.0, -3.0), Pos2::new(-1.0, -1.0)], clip).is_none());
    }
    #[test]
    fn cell_type_overlay_uses_cached_types_and_marks_uncached_formulas_separately() {
        let mut cell = Cell {
            value: "42".into(),
            kind: CellKind::Number,
            formula: Some("SUM(A1:A2)".into()),
            ..Default::default()
        };
        assert_eq!(cell_type_color(&cell), Some(Color32::from_rgb(34, 197, 94)));
        cell.kind = CellKind::Text;
        assert_eq!(
            cell_type_color(&cell),
            Some(Color32::from_rgb(245, 158, 11))
        );
        cell.kind = CellKind::Date;
        assert_eq!(
            cell_type_color(&cell),
            Some(Color32::from_rgb(59, 130, 246))
        );
        cell.kind = CellKind::Boolean;
        assert_eq!(
            cell_type_color(&cell),
            Some(Color32::from_rgb(139, 92, 246))
        );
        cell.kind = CellKind::Error;
        assert_eq!(cell_type_color(&cell), Some(Color32::from_rgb(239, 68, 68)));
        cell.kind = CellKind::Empty;
        cell.value.clear();
        assert_eq!(
            cell_type_color(&cell),
            Some(Color32::from_rgb(100, 116, 139))
        );
        cell.formula = None;
        assert_eq!(cell_type_color(&cell), None);
    }

    #[test]
    fn classification_boxes_preserve_all_provided_roles_and_source_coordinates() {
        let full = Bounds {
            top: 1,
            left: 1,
            bottom: 10,
            right: 4,
        };
        let title = Bounds {
            top: 1,
            left: 1,
            bottom: 1,
            right: 4,
        };
        let column = Bounds {
            top: 2,
            left: 2,
            bottom: 2,
            right: 4,
        };
        let row = Bounds {
            top: 3,
            left: 1,
            bottom: 10,
            right: 1,
        };
        let data = Bounds {
            top: 3,
            left: 2,
            bottom: 10,
            right: 4,
        };
        let mut table = Table {
            id: "t".into(),
            name: "매출".into(),
            page_id: "p".into(),
            bounds: full,
            title: Some(title),
            column_header: Some(column),
            row_header: Some(row),
            data,
            orientation: "matrix".into(),
            headers: vec![],
            evidence: String::new(),
        };
        let before = serde_json::to_value(&table).unwrap();
        let boxes = table_regions(&[&table], RegionMode::Both);
        assert_eq!(
            boxes.iter().map(|r| (r.role, r.bounds)).collect::<Vec<_>>(),
            vec![
                (RegionRole::Table, full),
                (RegionRole::Title, title),
                (RegionRole::ColumnHeader, column),
                (RegionRole::RowHeader, row),
                (RegionRole::Data, data)
            ]
        );
        assert_eq!(table_regions(&[&table], RegionMode::Tables).len(), 1);
        assert_eq!(
            table_regions(&[&table], RegionMode::Classification).len(),
            4
        );
        assert!(table_regions(&[&table], RegionMode::Hidden).is_empty());
        assert_eq!(serde_json::to_value(&table).unwrap(), before);
        table.title = None;
        table.column_header = Some(Bounds { top: 0, ..column });
        assert_eq!(
            table_regions(&[&table], RegionMode::Classification)
                .iter()
                .map(|r| r.role)
                .collect::<Vec<_>>(),
            vec![RegionRole::RowHeader, RegionRole::Data]
        );
    }

    #[test]
    fn overlay_painting_keeps_formula_value_formatting_and_merged_bounds_read_only() {
        let cell = Cell {
            row: 2,
            col: 3,
            value: "99".into(),
            kind: CellKind::Number,
            formula: Some("A1+1".into()),
            style: CellStyle {
                fill: Some("112233".into()),
                font_color: Some("ABCDEF".into()),
                bold: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let grid = Grid {
            rows: 3,
            cols: 4,
            cells: vec![cell.clone()],
            merges: vec![Bounds {
                top: 2,
                left: 3,
                bottom: 3,
                right: 4,
            }],
            ..Default::default()
        };
        let before = serde_json::to_value(&grid).unwrap();
        let ctx = egui::Context::default();
        let output = ctx.run(Default::default(), |ctx| {
            let painter = ctx.layer_painter(egui::LayerId::background());
            paint_cell_type(
                &painter,
                &grid.cells[0],
                Rect::from_min_size(Pos2::ZERO, Vec2::new(100.0, 40.0)),
                1.0,
            );
        });
        assert_eq!(
            output.shapes.len(),
            3,
            "type fill, type border, and formula border"
        );
        assert_eq!(serde_json::to_value(&grid).unwrap(), before);
        assert_eq!(merge_at(&grid, 3, 4), Some(grid.merges[0]));
    }
}
