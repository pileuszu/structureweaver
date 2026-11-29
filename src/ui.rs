//! Desktop presentation only: analysis and file I/O run on a worker thread.
use crate::{
    analysis,
    domain::*,
    export, ingest,
    llama::{LlamaClient, LlamaConfig},
    panel_icons::{self, Icon},
};
use eframe::egui::{self, Align2, Color32, FontId, RichText, Stroke, Vec2};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

// Editor-style light tokens, adapted from the requested FigCraft visual reference.
const BG: Color32 = Color32::from_rgb(247, 249, 252);
const PANEL: Color32 = Color32::WHITE;
const PANEL_ALT: Color32 = Color32::from_rgb(247, 249, 252);
const BORDER: Color32 = Color32::from_rgb(220, 227, 237);
const BORDER_STRONG: Color32 = Color32::from_rgb(202, 212, 225);
const TEXT: Color32 = Color32::from_rgb(52, 68, 95);
const MUTED: Color32 = Color32::from_rgb(91, 107, 130);
const ACCENT: Color32 = Color32::from_rgb(0, 122, 86);
const SELECTED: Color32 = Color32::from_rgb(224, 251, 241);
const LAVENDER: Color32 = Color32::from_rgb(151, 71, 255);
const WARM: Color32 = Color32::from_rgb(157, 101, 0);

pub fn run() -> anyhow::Result<()> {
    let initial = std::env::var_os("STRUCTUREWEAVER_OPEN_ANALYSIS")
        .map(|path| -> anyhow::Result<Analysis> {
            Ok(serde_json::from_slice(&std::fs::read(path)?)?)
        })
        .transpose()?;
    run_with_analysis(initial)
}

/// Open a previously exported analysis without invoking the model again.
pub fn run_with_analysis(initial: Option<Analysis>) -> anyhow::Result<()> {
    run_with_initial(initial, None)
}

pub fn run_with_document(path: PathBuf) -> anyhow::Result<()> {
    run_with_initial(None, Some(path))
}

fn run_with_initial(initial: Option<Analysis>, source: Option<PathBuf>) -> anyhow::Result<()> {
    let icon = image::load_from_memory(include_bytes!("../design/brand.png"))?.into_rgba8();
    let icon = egui::IconData {
        width: icon.width(),
        height: icon.height(),
        rgba: icon.into_raw(),
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("StructureWeaver")
            .with_icon(icon)
            .with_inner_size([1360.0, 900.0])
            .with_min_inner_size([1000.0, 680.0]),
        ..Default::default()
    };
    eframe::run_native(
        "StructureWeaver",
        options,
        Box::new(move |cc| {
            let mut app = Desktop::new(cc);
            if let Some(result) = initial {
                app.accept_result(result);
            } else if let Some(path) = source {
                app.view = View::Structure;
                app.load(&cc.egui_ctx, path);
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("Could not open desktop window: {e}"))
}

enum Event {
    Loaded(PathBuf, Document),
    Models(Vec<String>),
    Progress(String),
    Finished(Analysis),
    Exported(PathBuf),
    Error(String),
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum View {
    Diagram,
    Structure,
    Settings,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum SettingsSection {
    Server,
    Model,
}

struct Desktop {
    endpoint: String,
    model: String,
    models: Vec<String>,
    connected: bool,
    settings_section: SettingsSection,
    workspace_collapsed: bool,
    document: Option<Document>,
    file: Option<PathBuf>,
    result: Option<Analysis>,
    receiver: Option<mpsc::Receiver<Event>>,
    cancel: Arc<AtomicBool>,
    busy: bool,
    analyzing: bool,
    status: String,
    error: Option<String>,
    log: Vec<String>,
    view: View,
    selected_page: usize,
    selected_table: Option<String>,
    selected_entity: Option<String>,
    inspect_row: u32,
    inspect_col: u32,
    zoom: f32,
    sheet_view: crate::sheet_view::SheetView,
    chat: crate::chat::ChatPanel,
}

impl Desktop {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut visuals = egui::Visuals::light();
        visuals.panel_fill = BG;
        visuals.window_fill = PANEL;
        visuals.extreme_bg_color = BG;
        visuals.faint_bg_color = PANEL_ALT;
        visuals.override_text_color = Some(TEXT);
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
        visuals.widgets.inactive.weak_bg_fill = PANEL_ALT;
        visuals.widgets.inactive.bg_fill = PANEL_ALT;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
        visuals.selection.bg_fill = SELECTED;
        visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
        visuals.widgets.active.bg_fill = PANEL_ALT;
        visuals.widgets.hovered.bg_fill = PANEL_ALT;
        cc.egui_ctx.set_theme(egui::ThemePreference::Light);
        cc.egui_ctx.set_visuals(visuals);
        let mut style = (*cc.egui_ctx.style()).clone();
        style.spacing.item_spacing = Vec2::new(8.0, 6.0);
        style.spacing.button_padding = Vec2::new(8.0, 4.0);
        style.spacing.interact_size.y = 28.0;
        style.animation_time = 0.16;
        style
            .text_styles
            .insert(egui::TextStyle::Body, FontId::proportional(13.0));
        style
            .text_styles
            .insert(egui::TextStyle::Button, semibold_font(13.5));
        style
            .text_styles
            .insert(egui::TextStyle::Small, FontId::proportional(11.5));
        style
            .text_styles
            .insert(egui::TextStyle::Heading, semibold_font(24.0));
        style
            .text_styles
            .insert(egui::TextStyle::Monospace, FontId::monospace(13.0));
        cc.egui_ctx.set_style(style);

        // Embedded faces keep Korean and Latin typography consistent on every machine.
        // The dedicated family uses real SemiBold outlines instead of synthetic emphasis.
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert(
            "pretendard-regular".into(),
            egui::FontData::from_static(include_bytes!("../assets/fonts/Pretendard-Regular.otf"))
                .into(),
        );
        fonts.font_data.insert(
            "pretendard-semibold".into(),
            egui::FontData::from_static(include_bytes!("../assets/fonts/Pretendard-SemiBold.otf"))
                .into(),
        );
        let proportional = fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default();
        proportional.insert(0, "pretendard-regular".into());
        let mut semibold = proportional.clone();
        semibold.insert(0, "pretendard-semibold".into());
        fonts.families.insert(semibold_family(), semibold);
        // Preserve the default monospace face for coordinates/data; Korean falls back to Pretendard.
        fonts
            .families
            .entry(egui::FontFamily::Monospace)
            .or_default()
            .push("pretendard-regular".into());
        panel_icons::install(&mut fonts);
        cc.egui_ctx.set_fonts(fonts.clone());
        Self {
            endpoint: "http://127.0.0.1:9931/v1".into(),
            model: String::new(),
            models: vec![],
            connected: false,
            settings_section: SettingsSection::Server,
            workspace_collapsed: false,
            document: None,
            file: None,
            result: None,
            receiver: None,
            cancel: Arc::new(AtomicBool::new(false)),
            busy: false,
            analyzing: false,
            status: "엑셀 파일을 열어 분석을 시작하세요.".into(),
            error: None,
            log: vec![],
            view: View::Diagram,
            selected_page: 0,
            selected_table: None,
            selected_entity: None,
            inspect_row: 1,
            inspect_col: 1,
            zoom: 1.0,
            sheet_view: crate::sheet_view::SheetView::new(fonts),
            chat: Default::default(),
        }
    }

    fn worker(
        &mut self,
        ctx: &egui::Context,
        task: impl FnOnce(mpsc::Sender<Event>) + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        self.receiver = Some(rx);
        self.busy = true;
        self.error = None;
        let ctx = ctx.clone();
        thread::spawn(move || {
            let failure_tx = tx.clone();
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| task(tx))).is_err() {
                let _ = failure_tx.send(Event::Error("작업 중 예기치 않은 오류가 발생했습니다. 입력 파일을 확인한 뒤 다시 시도할 수 있습니다.".into()));
            }
            ctx.request_repaint();
        });
    }

    fn load(&mut self, ctx: &egui::Context, path: PathBuf) {
        if self.busy {
            return;
        }
        self.status = "통합 문서의 모든 시트를 읽고 있습니다…".into();
        self.worker(ctx, move |tx| {
            let event = match ingest::read_document(&path) {
                Ok(document) => Event::Loaded(path, document),
                Err(error) => Event::Error(format!("파일을 읽을 수 없습니다: {error:#}")),
            };
            let _ = tx.send(event);
        });
    }

    fn config(&self) -> LlamaConfig {
        LlamaConfig {
            base_url: self.endpoint.trim().trim_end_matches('/').into(),
            model: self.model.trim().into(),
            timeout_secs: 180,
        }
    }

    fn connect(&mut self, ctx: &egui::Context) {
        self.connected = false;
        self.status = "로컬 Llama에 연결하고 있습니다…".into();
        let config = self.config();
        self.worker(ctx, move |tx| {
            let event = match LlamaClient::new(config).and_then(|client| client.models()) {
                Ok(models) => Event::Models(models),
                Err(error) => Event::Error(format!("Llama 연결 실패: {error:#}")),
            };
            let _ = tx.send(event);
        });
    }

    fn start(&mut self, ctx: &egui::Context) {
        let Some(document) = self.document.clone() else {
            return;
        };
        let config = self.config();
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        self.analyzing = true;
        self.result = None;
        self.selected_table = None;
        self.selected_entity = None;
        self.log.clear();
        self.status = "문서 구조 분석을 시작합니다…".into();
        self.worker(ctx, move |tx| {
            let progress_tx = tx.clone();
            let outcome = analysis::analyze(
                document,
                config,
                move |message| {
                    let _ = progress_tx.send(Event::Progress(message));
                },
                cancel,
            );
            let event = match outcome {
                Ok(result) => Event::Finished(result),
                Err(error) => Event::Error(format!("분석이 중단되었습니다: {error:#}")),
            };
            let _ = tx.send(event);
        });
    }

    fn export(&mut self, ctx: &egui::Context) {
        let Some(result) = self.result.clone() else {
            return;
        };
        if let Some(directory) = rfd::FileDialog::new()
            .set_title("분석 결과 · Mermaid ERD · SQL 초안 저장")
            .pick_folder()
        {
            self.status = "분석 결과를 내보내고 있습니다…".into();
            self.worker(ctx, move |tx| {
                let event = match export::write_outputs(&result, &directory) {
                    Ok(()) => Event::Exported(directory),
                    Err(error) => Event::Error(format!("내보내기 실패: {error:#}")),
                };
                let _ = tx.send(event);
            });
        }
    }

    fn accept_result(&mut self, result: Analysis) {
        self.sheet_view.invalidate();
        let incomplete = result
            .pages
            .iter()
            .filter(|p| !matches!(p.state.as_str(), "complete" | "empty"))
            .count();
        self.status = format!(
            "테이블 {}개 · 엔터티 {}개 · 검토가 필요한 시트 {}개",
            result.tables.len(),
            result.schema.entities.len(),
            incomplete
        );
        self.selected_table = result.tables.first().map(|t| t.id.clone());
        self.selected_entity = result.schema.entities.first().map(|e| e.id.clone());
        self.model = result.model.clone();
        self.document = Some(result.document.clone());
        self.view = if result.tables.is_empty() {
            View::Structure
        } else {
            View::Diagram
        };
        self.selected_page = 0;
        self.result = Some(result);
        self.busy = false;
        self.analyzing = false;
    }

    fn poll(&mut self) {
        let events: Vec<_> = self
            .receiver
            .as_ref()
            .map(|rx| rx.try_iter().collect())
            .unwrap_or_default();
        for event in events {
            match event {
                Event::Progress(message) => {
                    self.status = message.clone();
                    self.log.push(message);
                }
                Event::Loaded(path, document) => {
                    self.sheet_view.invalidate();
                    self.status = format!(
                        "숨김 시트를 포함해 {}개 시트를 읽었습니다.",
                        document.pages.len()
                    );
                    self.file = Some(path);
                    self.document = Some(document);
                    self.result = None;
                    self.selected_page = 0;
                    self.selected_table = None;
                    self.selected_entity = None;
                    self.inspect_row = 1;
                    self.inspect_col = 1;
                    self.log.clear();
                    self.busy = false;
                }
                Event::Models(models) => {
                    self.connected = true;
                    self.status = format!("Llama 연결 완료 · 사용 가능한 모델 {}개", models.len());
                    if !models.contains(&self.model) {
                        self.model = models.first().cloned().unwrap_or_default();
                    }
                    if models.is_empty() {
                        self.status =
                            "Llama에 연결했지만 모델이 없습니다. 이미지 입력을 지원하는 모델을 불러오세요."
                                .into();
                    }
                    self.models = models;
                    self.busy = false;
                }
                Event::Finished(result) => self.accept_result(result),
                Event::Exported(path) => {
                    self.status = format!("저장 완료: {}", path.display());
                    self.busy = false;
                }
                Event::Error(message) => {
                    self.error = Some(message);
                    self.status = "작업을 완료하지 못했습니다. 아래 내용을 확인하세요.".into();
                    self.busy = false;
                    self.analyzing = false;
                }
            }
        }
        if !self.busy {
            self.receiver = None;
        }
    }

    fn settings_sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("workspace")
            .resizable(false)
            .exact_width(236.0)
            .frame(egui::Frame::NONE.fill(PANEL))
            .show_animated(ctx, !self.workspace_collapsed, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                panel_icons::panel_header(ui, |ui| {
                    panel_icons::title(ui, "설정");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if panel_icons::panel_button(ui, false, false).clicked() {
                            self.workspace_collapsed = true;
                        }
                    });
                });
                egui::Frame::NONE.inner_margin(12.0).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for (section, label, icon) in [
                        (SettingsSection::Server, "서버 연결", Icon::Server),
                        (SettingsSection::Model, "분석 모델", Icon::Model),
                    ] {
                        let selected = self.settings_section == section;
                        let (rect, response) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), 38.0),
                            egui::Sense::click(),
                        );
                        response.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::Button,
                                ui.is_enabled(),
                                label,
                            )
                        });
                        if response.hovered() || response.has_focus() {
                            ui.painter().rect_filled(rect, 6.0, PANEL_ALT);
                        }
                        let color = if selected { ACCENT } else { TEXT };
                        panel_icons::paint_icon(
                            ui.painter(),
                            egui::Rect::from_center_size(
                                rect.left_center() + Vec2::new(17.0, 0.0),
                                Vec2::splat(18.0),
                            ),
                            icon,
                            color,
                        );
                        ui.painter().text(
                            rect.left_center() + Vec2::new(34.0, 0.0),
                            Align2::LEFT_CENTER,
                            label,
                            if selected {
                                semibold_font(13.0)
                            } else {
                                FontId::proportional(13.0)
                            },
                            color,
                        );
                        if response.clicked() {
                            self.settings_section = section;
                        }
                    }
                });
            });
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("settings-page")
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_max_width(ui.available_width().min(640.0));
                    let (title, description) = match self.settings_section {
                        SettingsSection::Server => (
                            "서버 연결",
                            "Llama 앱에서 실행한 로컬 API 서버에 연결합니다.",
                        ),
                        SettingsSection::Model => (
                            "분석 모델",
                            "문서의 구조를 분석할 이미지 입력 지원 모델을 선택합니다.",
                        ),
                    };
                    ui.heading(title);
                    ui.add_space(4.0);
                    ui.label(RichText::new(description).size(13.0).color(MUTED));
                    ui.add_space(28.0);
                    ui.add_enabled_ui(!self.busy, |ui| match self.settings_section {
                        SettingsSection::Server => {
                            ui.label(RichText::new("서버 주소").family(semibold_family()));
                            ui.add_space(4.0);
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut self.endpoint)
                                        .desired_width(f32::INFINITY)
                                        .hint_text("http://127.0.0.1:9931/v1"),
                                )
                                .changed()
                            {
                                self.connected = false;
                                self.models.clear();
                            }
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("문서는 이 컴퓨터의 Llama에서 분석합니다.")
                                    .size(12.0)
                                    .color(MUTED),
                            );
                        }
                        SettingsSection::Model => {
                            ui.label(RichText::new("모델 ID").family(semibold_family()));
                            ui.add_space(4.0);
                            ui.add(
                                egui::TextEdit::singleline(&mut self.model)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("목록에서 선택하거나 모델 ID를 직접 입력하세요"),
                            );
                            ui.add_space(22.0);
                            ui.label(RichText::new("사용 가능한 모델").family(semibold_family()));
                            ui.add_space(8.0);
                            if self.models.is_empty() {
                                ui.label(
                                    RichText::new(if self.connected {
                                        "Llama 앱에서 모델을 불러온 뒤 목록을 새로고침하세요."
                                    } else {
                                        "서버에 연결하면 사용 가능한 모델이 표시됩니다."
                                    })
                                    .size(13.0)
                                    .color(MUTED),
                                );
                            } else {
                                for model in &self.models {
                                    let current = self.model == *model;
                                    let label = RichText::new(short_model(model))
                                        .family(if current {
                                            semibold_family()
                                        } else {
                                            egui::FontFamily::Proportional
                                        })
                                        .color(if current { ACCENT } else { TEXT });
                                    if ui
                                        .add(
                                            egui::Button::new(if current {
                                                label.underline()
                                            } else {
                                                label
                                            })
                                            .frame(false),
                                        )
                                        .on_hover_text(model)
                                        .clicked()
                                    {
                                        self.model = model.clone();
                                    }
                                }
                            }
                        }
                    });
                    ui.add_space(24.0);
                    ui.horizontal(|ui| {
                        let action = match self.settings_section {
                            SettingsSection::Server => "서버 연결 / 확인",
                            SettingsSection::Model => "모델 목록 새로고침",
                        };
                        if ui
                            .add_enabled(!self.busy, egui::Button::new(action))
                            .clicked()
                        {
                            self.connect(ui.ctx());
                        }
                        ui.label(
                            RichText::new(if self.connected {
                                "연결됨"
                            } else if self.busy {
                                "작업 중"
                            } else {
                                "연결 대기"
                            })
                            .size(12.0)
                            .color(if self.connected {
                                ACCENT
                            } else {
                                MUTED
                            }),
                        );
                    });
                    if let Some(error) = &self.error {
                        ui.add_space(12.0);
                        ui.colored_label(WARM, error);
                    }
                });
            });
    }

    fn sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("workspace")
            .resizable(false)
            .exact_width(236.0)
            .frame(egui::Frame::NONE.fill(PANEL))
            .show_animated(ctx, !self.workspace_collapsed, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                panel_icons::panel_header(ui, |ui| {
                    panel_icons::title(ui, "파일");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if crate::panel_icons::panel_button(ui, false, false).clicked() {
                            self.workspace_collapsed = true;
                        }
                    });
                });
                egui::ScrollArea::vertical()
                    .id_salt("workspace-scroll")
                    .show(ui, |ui| {
                        egui::Frame::NONE.inner_margin(14.0).show(ui, |ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                            if let Some(document) = &self.document {
                                card_frame().show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&document.name)
                                                .size(13.5)
                                                .family(semibold_family()),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&document.name);
                                    ui.add_space(3.0);
                                    ui.label(
                                        RichText::new(format!(
                                            "{}개 시트 · 원본 좌표 유지",
                                            document.pages.len()
                                        ))
                                        .size(11.5)
                                        .color(MUTED),
                                    );
                                });
                                ui.add_space(8.0);
                            }
                            let add_file = ui
                                .add_enabled_ui(!self.busy, |ui| {
                                    let response = ui.add(
                                        egui::Button::new("")
                                            .min_size(Vec2::new(ui.available_width(), 40.0))
                                            .fill(PANEL_ALT)
                                            .stroke(Stroke::new(1.0_f32, BORDER))
                                            .corner_radius(6.0),
                                    );
                                    response.widget_info(|| {
                                        egui::WidgetInfo::labeled(
                                            egui::WidgetType::Button,
                                            ui.is_enabled(),
                                            "파일 추가하기",
                                        )
                                    });
                                    let label_font = semibold_font(13.0);
                                    let label_width = ui
                                        .painter()
                                        .layout_no_wrap(
                                            "파일 추가하기".to_owned(),
                                            label_font.clone(),
                                            TEXT,
                                        )
                                        .size()
                                        .x;
                                    let group_start = response.rect.center()
                                        - Vec2::new((18.0 + 8.0 + label_width) / 2.0, 0.0);
                                    panel_icons::paint_icon(
                                        ui.painter(),
                                        egui::Rect::from_center_size(
                                            group_start + Vec2::new(9.0, 0.0),
                                            Vec2::splat(18.0),
                                        ),
                                        Icon::FolderPlus,
                                        MUTED,
                                    );
                                    ui.painter().text(
                                        group_start + Vec2::new(26.0, 0.0),
                                        Align2::LEFT_CENTER,
                                        "파일 추가하기",
                                        label_font,
                                        TEXT,
                                    );
                                    response
                                })
                                .inner;
                            if add_file.clicked()
                                && let Some(path) = rfd::FileDialog::new()
                                    .add_filter("Excel", &["xlsx", "xlsm"])
                                    .pick_file()
                            {
                                self.load(ctx, path);
                            }
                            if let Some(document) = &self.document {
                                ui.add_space((12.0 - ui.spacing().item_spacing.y).max(0.0));
                                ui.horizontal(|ui| {
                                    eyebrow(ui, "시트 탐색", MUTED);
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            metadata_label(
                                                ui,
                                                &document.pages.len().to_string(),
                                                MUTED,
                                            );
                                        },
                                    );
                                });
                                ui.add_space(7.0);
                                egui::ScrollArea::vertical()
                                    .id_salt("sheet-list")
                                    .max_height(235.0)
                                    .show(ui, |ui| {
                                        for (index, page) in document.pages.iter().enumerate() {
                                            let selected = self.selected_page == index;
                                            let (rect, response) = ui.allocate_exact_size(
                                                Vec2::new(ui.available_width(), 53.0),
                                                egui::Sense::click(),
                                            );
                                            response.widget_info(|| {
                                                egui::WidgetInfo::labeled(
                                                    egui::WidgetType::Button,
                                                    ui.is_enabled(),
                                                    &page.name,
                                                )
                                            });
                                            let painter = ui.painter();
                                            if response.hovered() {
                                                painter.rect_filled(rect, 0.0, PANEL_ALT);
                                            }
                                            let icon = rect.min + Vec2::new(16.0, 18.0);
                                            panel_icons::paint_icon(
                                                painter,
                                                egui::Rect::from_center_size(
                                                    icon,
                                                    Vec2::splat(18.0),
                                                ),
                                                Icon::Grid,
                                                if selected { ACCENT } else { MUTED },
                                            );
                                            let sheet_font = if selected {
                                                semibold_font(13.5)
                                            } else {
                                                FontId::proportional(13.5)
                                            };
                                            painter.text(
                                                rect.min + Vec2::new(31.0, 18.0),
                                                Align2::LEFT_CENTER,
                                                fit_label(
                                                    painter,
                                                    &page.name,
                                                    sheet_font.clone(),
                                                    rect.width() - 40.0,
                                                ),
                                                sheet_font,
                                                if selected { TEXT } else { MUTED },
                                            );
                                            if let Some(grid) = &page.grid {
                                                painter.text(
                                                    rect.min + Vec2::new(31.0, 37.0),
                                                    Align2::LEFT_CENTER,
                                                    format!(
                                                        "{} × {}{}",
                                                        grid.rows,
                                                        grid.cols,
                                                        if page.hidden { " · 숨김" } else { "" }
                                                    ),
                                                    FontId::proportional(11.5),
                                                    MUTED,
                                                );
                                            }
                                            if response.clicked() {
                                                self.selected_page = index;
                                                self.inspect_row = 1;
                                                self.inspect_col = 1;
                                                self.selected_table = self
                                                    .result
                                                    .as_ref()
                                                    .and_then(|r| {
                                                        r.tables
                                                            .iter()
                                                            .find(|t| t.page_id == page.id)
                                                    })
                                                    .map(|t| t.id.clone());
                                                self.view = View::Structure;
                                            }
                                            response.on_hover_text(&page.name);
                                        }
                                    });
                            }
                            if self.view == View::Structure {
                                self.source_tools(ui);
                            }
                        });
                    });
            });
    }

    fn source_tools(&mut self, ui: &mut egui::Ui) {
        let Some(document) = self.document.as_ref() else {
            return;
        };
        let Some(page) = document.pages.get(self.selected_page) else {
            return;
        };
        let Some(grid) = &page.grid else {
            return;
        };
        ui.add_space(16.0);
        ui.separator();
        ui.add_space(10.0);
        eyebrow(ui, "시트 도구", MUTED);
        if page.hidden {
            ui.label(
                RichText::new("숨김 시트 · 분석에 포함됨")
                    .size(11.5)
                    .color(WARM),
            );
        }
        ui.add_space(6.0);
        let tables: Vec<_> = self
            .result
            .as_ref()
            .map(|r| r.tables.iter().filter(|t| t.page_id == page.id).collect())
            .unwrap_or_default();
        if !tables.is_empty() {
            ui.menu_button(
                format!("분석한 구조 · {}개 테이블", tables.len()),
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for table in &tables {
                            let selected = self.selected_table.as_ref() == Some(&table.id);
                            let label = RichText::new(&table.name).family(if selected {
                                semibold_family()
                            } else {
                                egui::FontFamily::Proportional
                            });
                            if ui
                                .add(
                                    egui::Button::new(if selected {
                                        label.underline()
                                    } else {
                                        label
                                    })
                                    .frame(false),
                                )
                                .clicked()
                            {
                                self.selected_table = Some(table.id.clone());
                            }
                        }
                    });
                    if let Some(table) = tables
                        .iter()
                        .find(|t| Some(&t.id) == self.selected_table.as_ref())
                    {
                        egui::ScrollArea::vertical()
                            .id_salt("source-analysis-details")
                            .max_height(155.0)
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    for (name, bounds) in [
                                        ("테이블", Some(table.bounds)),
                                        ("제목", table.title),
                                        ("열 헤더", table.column_header),
                                        ("행 헤더", table.row_header),
                                        ("값", Some(table.data)),
                                    ] {
                                        if let Some(bounds) = bounds {
                                            ui.label(format!("{name} {}", range_name(bounds)));
                                        }
                                    }
                                });
                                ui.menu_button(
                                    format!("헤더 계층 · {}개 노드", table.headers.len()),
                                    |ui| {
                                        for header in &table.headers {
                                            let parent = header
                                                .parent_id
                                                .as_ref()
                                                .and_then(|id| {
                                                    table.headers.iter().find(|h| &h.id == id)
                                                })
                                                .map(|h| h.label.as_str())
                                                .unwrap_or("root");
                                            ui.label(format!(
                                                "{}  {} → {}  [{}]",
                                                header.axis,
                                                parent,
                                                header.label,
                                                range_name(header.bounds)
                                            ));
                                        }
                                    },
                                );
                            });
                    }
                },
            );
        }

        self.sheet_view.controls(
            ui,
            &format!("{}:{}", document.id, page.id),
            grid,
            (&mut self.inspect_row, &mut self.inspect_col),
            &tables,
        );
        if let Some(result) = &self.result {
            let incomplete = result
                .pages
                .iter()
                .filter(|page| !matches!(page.state.as_str(), "complete" | "empty"))
                .count();
            if incomplete > 0 {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!("검토가 필요한 시트 {incomplete}개"))
                        .size(12.0)
                        .color(WARM),
                )
                .on_hover_text(
                    result
                        .pages
                        .iter()
                        .filter(|page| !matches!(page.state.as_str(), "complete" | "empty"))
                        .map(|page| format!("{}: {}", page.page_name, page.message))
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
            }
        }
    }

    fn structure(&mut self, ui: &mut egui::Ui) {
        let Some(document) = self.document.as_ref() else {
            return;
        };
        let Some(page) = document.pages.get(self.selected_page) else {
            return;
        };
        let tables: Vec<_> = self
            .result
            .as_ref()
            .map(|r| r.tables.iter().filter(|t| t.page_id == page.id).collect())
            .unwrap_or_default();
        if let Some(grid) = &page.grid {
            self.sheet_view.show(
                ui,
                &format!("{}:{}", document.id, page.id),
                grid,
                (&mut self.inspect_row, &mut self.inspect_col),
                &tables,
            );
        } else {
            ui.label("이 페이지는 시트 미리보기를 지원하지 않습니다.");
        }
    }

    fn diagram(&mut self, ui: &mut egui::Ui) {
        let Some(result) = self.result.as_ref() else {
            self.empty(ui);
            return;
        };
        if result.schema.entities.is_empty() {
            card_frame().show(ui, |ui| {
                ui.label("생성된 엔터티가 없습니다. 원본 시트와 분석 상태를 확인하세요.");
            });
            if ui
                .add_enabled(!self.busy, egui::Button::new("결과 저장"))
                .clicked()
            {
                self.export(ui.ctx());
            }
            return;
        }
        let z = self.zoom;
        let card_width = 252.0 * z;
        let col_gap = 64.0 * z;
        let row_gap = 65.0 * z;
        let available = (ui.available_width() - 2.0).max(280.0);
        let columns = (((available - 36.0 + col_gap) / (card_width + col_gap)).floor() as usize)
            .clamp(1, 3)
            .min(result.schema.entities.len());
        let content_width =
            (columns as f32 * card_width + columns.saturating_sub(1) as f32 * col_gap + 36.0)
                .max(available);
        let mut positions = HashMap::new();
        let mut y = 28.0;
        for chunk in result.schema.entities.chunks(columns) {
            let row_width =
                chunk.len() as f32 * card_width + chunk.len().saturating_sub(1) as f32 * col_gap;
            let origin_x = (content_width - row_width) * 0.5;
            let max_height = chunk
                .iter()
                .map(|e| 92.0 + 27.0 * e.attributes.len().max(1) as f32)
                .fold(0.0f32, f32::max)
                * z;
            for (col, entity) in chunk.iter().enumerate() {
                positions.insert(
                    entity.id.clone(),
                    egui::Rect::from_min_size(
                        egui::pos2(origin_x + col as f32 * (card_width + col_gap), y),
                        Vec2::new(
                            card_width,
                            (92.0 + 27.0 * entity.attributes.len().max(1) as f32) * z,
                        ),
                    ),
                );
            }
            y += max_height + row_gap;
        }
        let canvas_height = (ui.available_height() - 35.0).max(220.0);
        let graph = egui::Frame::NONE
            .fill(BG)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .corner_radius(2.0)
            .show(ui, |ui| {
                egui::ScrollArea::both()
                    .id_salt("erd-canvas")
                    .auto_shrink([false, false])
                    .max_height(canvas_height)
                    .show(ui, |ui| {
                        let size =
                            Vec2::new(content_width, (y - row_gap + 90.0).max(canvas_height));
                        let (canvas, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                        let painter = ui.painter_at(canvas);
                        let visible = painter.clip_rect().intersect(canvas);
                        let dot_step = 24.0;
                        let start_x = canvas.left()
                            + ((visible.left() - canvas.left()) / dot_step).floor() * dot_step;
                        let start_y = canvas.top()
                            + ((visible.top() - canvas.top()) / dot_step).floor() * dot_step;
                        for row in 0..=((visible.height() / dot_step) as usize + 1) {
                            for col in 0..=((visible.width() / dot_step) as usize + 1) {
                                painter.circle_filled(
                                    egui::pos2(
                                        start_x + col as f32 * dot_step,
                                        start_y + row as f32 * dot_step,
                                    ),
                                    0.85,
                                    BORDER,
                                );
                            }
                        }
                        for (index, relation) in result.schema.relationships.iter().enumerate() {
                            let (Some(from), Some(to)) = (
                                positions.get(&relation.from_entity),
                                positions.get(&relation.to_entity),
                            ) else {
                                continue;
                            };
                            let from = from.translate(canvas.min.to_vec2());
                            let to = to.translate(canvas.min.to_vec2());
                            let row_for = |id: &str, attr: &str| {
                                result
                                    .schema
                                    .entities
                                    .iter()
                                    .find(|e| e.id == id)
                                    .and_then(|e| e.attributes.iter().position(|a| a.name == attr))
                                    .unwrap_or(0) as f32
                            };
                            let fy = from.top()
                                + (72.0
                                    + row_for(&relation.from_entity, &relation.from_attribute)
                                        * 27.0)
                                    * z;
                            let ty = to.top()
                                + (72.0
                                    + row_for(&relation.to_entity, &relation.to_attribute) * 27.0)
                                    * z;
                            let mut points = Vec::new();
                            if (from.center().x - to.center().x).abs() < card_width * 0.6 {
                                let lane = from.right().max(to.right())
                                    + (22.0 + (index % 3) as f32 * 8.0) * z;
                                points.extend([
                                    egui::pos2(from.right(), fy),
                                    egui::pos2(lane, fy),
                                    egui::pos2(lane, ty),
                                    egui::pos2(to.right(), ty),
                                ]);
                            } else if from.center().x < to.center().x {
                                let lane = (from.right() + to.left()) * 0.5;
                                points.extend([
                                    egui::pos2(from.right(), fy),
                                    egui::pos2(lane, fy),
                                    egui::pos2(lane, ty),
                                    egui::pos2(to.left(), ty),
                                ]);
                            } else {
                                let lane = (from.left() + to.right()) * 0.5;
                                points.extend([
                                    egui::pos2(from.left(), fy),
                                    egui::pos2(lane, fy),
                                    egui::pos2(lane, ty),
                                    egui::pos2(to.right(), ty),
                                ]);
                            }
                            let color = if self.selected_entity.as_ref().is_some_and(|id| {
                                id == &relation.from_entity || id == &relation.to_entity
                            }) {
                                ACCENT
                            } else {
                                LAVENDER
                            };
                            painter.extend(egui::Shape::dashed_line(
                                &points,
                                Stroke::new(1.5_f32, color),
                                6.0,
                                4.0,
                            ));
                            let start = points[0];
                            let end = points[3];
                            painter.circle_filled(start, 3.0 * z, color);
                            let direction = if end.x >= points[2].x { -1.0 } else { 1.0 };
                            painter.line_segment(
                                [end, end + Vec2::new(7.0 * direction, -4.0) * z],
                                Stroke::new(1.5_f32, color),
                            );
                            painter.line_segment(
                                [end, end + Vec2::new(7.0 * direction, 4.0) * z],
                                Stroke::new(1.5_f32, color),
                            );
                            let label_pos = egui::pos2(points[1].x, (fy + ty) * 0.5 - 10.0);
                            let label_rect =
                                egui::Rect::from_center_size(label_pos, Vec2::new(42.0, 20.0));
                            painter.rect_filled(label_rect, 5.0, PANEL_ALT);
                            painter.text(
                                label_pos,
                                Align2::CENTER_CENTER,
                                cardinality_label(&relation.cardinality),
                                FontId::monospace(11.0),
                                color,
                            );
                        }
                        for entity in &result.schema.entities {
                            let rect = positions[&entity.id].translate(canvas.min.to_vec2());
                            let selected = self.selected_entity.as_ref() == Some(&entity.id);
                            let response =
                                ui.interact(rect, ui.id().with(&entity.id), egui::Sense::click());
                            response.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::WidgetType::Button,
                                    ui.is_enabled(),
                                    &entity.name,
                                )
                            });
                            painter.rect_filled(
                                rect.translate(Vec2::new(0.0, 4.0)),
                                10.0,
                                Color32::from_black_alpha(16),
                            );
                            painter.rect_filled(
                                rect,
                                10.0,
                                if response.hovered() { PANEL_ALT } else { PANEL },
                            );
                            painter.rect_stroke(
                                rect,
                                10.0,
                                Stroke::new(
                                    if selected { 1.7_f32 } else { 1.0_f32 },
                                    if selected { ACCENT } else { BORDER },
                                ),
                                egui::StrokeKind::Inside,
                            );
                            let accent = if selected { ACCENT } else { LAVENDER };
                            painter.line_segment(
                                [
                                    rect.min + Vec2::new(12.0, 1.0),
                                    egui::pos2(rect.right() - 12.0, rect.top() + 1.0),
                                ],
                                Stroke::new(2.0_f32, accent),
                            );
                            painter.text(
                                rect.min + Vec2::new(15.0, 23.0) * z,
                                Align2::LEFT_CENTER,
                                fit_label(
                                    &painter,
                                    &entity.name,
                                    semibold_font(16.0 * z),
                                    card_width - 30.0 * z,
                                ),
                                semibold_font(16.0 * z),
                                TEXT,
                            );
                            let sheet = result
                                .tables
                                .iter()
                                .find(|t| t.id == entity.table_id)
                                .and_then(|t| {
                                    result.document.pages.iter().find(|p| p.id == t.page_id)
                                })
                                .map(|p| p.name.as_str())
                                .unwrap_or(&entity.table_id);
                            painter.text(
                                rect.min + Vec2::new(15.0, 44.0) * z,
                                Align2::LEFT_CENTER,
                                fit_label(
                                    &painter,
                                    &format!("{sheet} · {}개 행", entity.row_count),
                                    FontId::proportional(11.0 * z),
                                    card_width - 30.0 * z,
                                ),
                                FontId::proportional(11.0 * z),
                                MUTED,
                            );
                            painter.line_segment(
                                [
                                    rect.min + Vec2::new(0.0, 58.0) * z,
                                    egui::pos2(rect.right(), rect.top() + 58.0 * z),
                                ],
                                Stroke::new(1.0_f32, BORDER),
                            );
                            for (index, attr) in entity.attributes.iter().enumerate() {
                                let point =
                                    rect.min + Vec2::new(14.0, 72.0 + index as f32 * 27.0) * z;
                                let foreign = result.schema.relationships.iter().any(|r| {
                                    r.from_entity == entity.id && r.from_attribute == attr.name
                                });
                                let (badge, color) = if attr.primary_key {
                                    ("PK", WARM)
                                } else if foreign {
                                    ("FK", LAVENDER)
                                } else {
                                    ("·", MUTED)
                                };
                                painter.text(
                                    point,
                                    Align2::LEFT_CENTER,
                                    badge,
                                    FontId::monospace(11.0 * z),
                                    color,
                                );
                                painter.text(
                                    point + Vec2::new(26.0, 0.0) * z,
                                    Align2::LEFT_CENTER,
                                    fit_label(
                                        &painter,
                                        &attr.name,
                                        FontId::proportional(12.5 * z),
                                        card_width - 104.0 * z,
                                    ),
                                    FontId::proportional(12.5 * z),
                                    TEXT,
                                );
                                painter.text(
                                    egui::pos2(rect.right() - 12.0 * z, point.y),
                                    Align2::RIGHT_CENTER,
                                    &attr.data_type,
                                    FontId::monospace(11.0 * z),
                                    MUTED,
                                );
                            }
                            painter.text(
                                egui::pos2(rect.left() + 14.0 * z, rect.bottom() - 14.0 * z),
                                Align2::LEFT_CENTER,
                                "원본 셀에서 추론한 모델",
                                FontId::proportional(11.0 * z),
                                MUTED,
                            );
                            if response.clicked() {
                                self.selected_entity = Some(entity.id.clone());
                            }
                            response.on_hover_text(format!(
                                "{} · {}개 속성\n선택하면 연결된 관계를 강조합니다.",
                                entity.name,
                                entity.attributes.len()
                            ));
                        }
                    });
            });
        let toolbar = egui::Rect::from_center_size(
            egui::pos2(
                graph.response.rect.center().x,
                graph.response.rect.bottom() - 34.0,
            ),
            Vec2::new(242.0, 44.0),
        );
        ui.painter().rect_filled(
            toolbar.translate(Vec2::new(0.0, 3.0)),
            13.0,
            Color32::from_black_alpha(15),
        );
        let mut export_requested = false;
        ui.scope_builder(egui::UiBuilder::new().max_rect(toolbar), |ui| {
            egui::Frame::NONE
                .fill(PANEL)
                .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
                .corner_radius(13.0)
                .inner_margin(egui::Margin::symmetric(9, 7))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        if panel_icons::icon_button(ui, Icon::Minus, "축소").clicked() {
                            self.zoom = (self.zoom - 0.1).max(0.7);
                        }
                        ui.label(RichText::new(format!("{:.0}%", self.zoom * 100.0)).size(13.0));
                        if panel_icons::icon_button(ui, Icon::Plus, "확대").clicked() {
                            self.zoom = (self.zoom + 0.1).min(1.35);
                        }
                        ui.separator();
                        if panel_icons::icon_button(ui, Icon::Fit, "화면 맞춤").clicked() {
                            self.zoom = 1.0;
                        }
                        ui.separator();
                        export_requested = ui
                            .add_enabled_ui(!self.busy, |ui| {
                                panel_icons::icon_button(ui, Icon::Download, "결과 저장")
                                    .on_hover_text(
                                        "JSON 분석 결과, Mermaid ERD, SQL 초안을 저장합니다.",
                                    )
                                    .clicked()
                            })
                            .inner;
                    });
                });
        });
        ui.add_space(7.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("점선 = 관계 후보").size(11.5).color(ACCENT));
            ui.label(RichText::new("·").color(MUTED));
            ui.label(
                RichText::new("PK / FK는 관측값 기반 추론입니다. 적용 전 검토하세요.")
                    .size(11.5)
                    .color(MUTED),
            );
        });
        if export_requested {
            self.export(ui.ctx());
        }
    }

    fn empty(&self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("welcome")
            .show(ui, |ui| {
                ui.add_space(28.0);
                ui.vertical_centered(|ui| {
                    woven_mark(ui, 62.0);
                    ui.add_space(18.0);
                    ui.label(
                        RichText::new("문서에 숨은 구조를 발견하세요.")
                            .size(28.0)
                            .color(TEXT)
                            .family(semibold_family()),
                    );
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("흩어진 시트와 복잡한 헤더를, 연결된 데이터 모델로.")
                            .size(15.0)
                            .color(MUTED),
                    );
                    ui.add_space(30.0);
                    let width = ui.available_width().min(600.0);
                    for (number, title, detail, color) in [
                        (
                            "01",
                            "엑셀 파일을 불러오세요",
                            "모든 시트와 병합 헤더, 숨김 영역까지 읽습니다.",
                            ACCENT,
                        ),
                        (
                            "02",
                            "로컬 Llama로 구조를 분석하세요",
                            "시트 이미지와 정확한 셀 정보를 함께 해석합니다.",
                            LAVENDER,
                        ),
                        (
                            "03",
                            "관계를 검토하고 ERD를 내보내세요",
                            "원본 셀을 추적하며 키와 관계 후보를 검토합니다.",
                            WARM,
                        ),
                    ] {
                        card_frame().show(ui, |ui| {
                            ui.set_width((width - 26.0).max(200.0));
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(number).size(26.0).color(color));
                                ui.add_space(10.0);
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(title).size(15.0).family(semibold_family()),
                                    );
                                    ui.add_space(4.0);
                                    ui.label(RichText::new(detail).size(13.0).color(MUTED));
                                });
                            });
                        });
                        ui.add_space(10.0);
                    }
                    ui.add_space(15.0);
                    ui.label(
                        RichText::new("EXCEL  →  STRUCTURE  →  ERD")
                            .size(11.5)
                            .color(MUTED),
                    );
                });
            });
    }

    fn overview(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(match self.view {
                    View::Diagram => "관계 다이어그램",
                    View::Structure => "테이블 · 원본",
                    View::Settings => "설정",
                })
                .size(13.5)
                .family(semibold_family()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(result) = &self.result {
                    ui.label(
                        RichText::new(format!(
                            "{}개 시트  ·  {}개 엔터티  ·  {}개 관계 후보",
                            result.document.pages.len(),
                            result.schema.entities.len(),
                            result.schema.relationships.len()
                        ))
                        .size(11.5)
                        .color(MUTED),
                    );
                } else {
                    ui.label(
                        RichText::new("Excel → Structure → ERD")
                            .size(11.5)
                            .color(MUTED),
                    );
                }
            });
        });
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(10.0);
    }

    fn toolrail(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("toolrail")
            .resizable(false)
            .exact_width(56.0)
            .frame(egui::Frame::NONE.fill(PANEL).inner_margin(egui::Margin {
                left: 14,
                right: 14,
                top: 6,
                bottom: 14,
            }))
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                for (view, label, icon) in [
                    (View::Diagram, "관계", Icon::Relations),
                    (View::Structure, "원본", Icon::Grid),
                ] {
                    if panel_icons::icon_button_colored(
                        ui,
                        icon,
                        label,
                        if self.view == view { ACCENT } else { MUTED },
                    )
                    .clicked()
                    {
                        self.view = view;
                    }
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                    if panel_icons::icon_button_colored(
                        ui,
                        Icon::Settings,
                        "설정",
                        if self.view == View::Settings {
                            ACCENT
                        } else {
                            MUTED
                        },
                    )
                    .on_hover_text("설정 · ⌘,")
                    .clicked()
                    {
                        self.view = View::Settings;
                        self.workspace_collapsed = false;
                    }
                });
            });
    }

    fn workspace_restore(&mut self, ctx: &egui::Context) {
        if !self.workspace_collapsed {
            return;
        }
        let position = ctx.available_rect().left_top() + Vec2::new(6.0, 6.0);
        egui::Area::new(egui::Id::new("workspace-restore"))
            .order(egui::Order::Foreground)
            .movable(false)
            .fixed_pos(position)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(PANEL)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .corner_radius(6.0)
                    .inner_margin(3.0)
                    .show(ui, |ui| {
                        if panel_icons::panel_button(ui, false, true).clicked() {
                            self.workspace_collapsed = false;
                        }
                    });
            });
    }
}

impl eframe::App for Desktop {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();
        if ctx.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::Comma)) {
            self.view = View::Settings;
            self.workspace_collapsed = false;
        }

        if self.busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
        let dropped = ctx.input(|i| i.raw.dropped_files.first().and_then(|f| f.path.clone()));
        if let Some(path) = dropped {
            self.load(ctx, path);
        }
        egui::TopBottomPanel::bottom("status")
            .frame(
                egui::Frame::NONE
                    .fill(PANEL)
                    .inner_margin(egui::Margin::symmetric(13, 6)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if self.busy {
                        ui.spinner();
                    } else {
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
                        ui.painter().circle_filled(
                            rect.center(),
                            2.5,
                            if self.error.is_some() { WARM } else { ACCENT },
                        );
                    }
                    ui.add(
                        egui::Label::new(RichText::new(&self.status).size(11.5).color(MUTED))
                            .truncate(),
                    )
                    .on_hover_text(&self.status);
                });
                if let Some(error) = &self.error {
                    egui::ScrollArea::vertical()
                        .id_salt("status-error")
                        .max_height(70.0)
                        .show(ui, |ui| {
                            ui.colored_label(Color32::from_rgb(183, 45, 28), error);
                        });
                }
            });
        self.toolrail(ctx);
        if self.view == View::Settings {
            self.settings_sidebar(ctx);
        } else {
            self.sidebar(ctx);
        }
        self.workspace_restore(ctx);
        let chat_actions = self.chat.show(
            ctx,
            crate::chat::ChatModelConfig {
                endpoint: &self.endpoint,
                selected: &mut self.model,
                available: &self.models,
                refreshing: self.busy,
                analyzing: self.analyzing,
                cancelling: self.cancel.load(Ordering::Relaxed),
            },
            self.document.as_ref(),
            self.result.as_ref(),
        );
        if chat_actions.refresh_models && !self.busy {
            self.connect(ctx);
        }
        if chat_actions.analyze {
            self.start(ctx);
        }
        if chat_actions.cancel {
            self.cancel.store(true, Ordering::Relaxed);
            self.status = "취소를 요청했습니다. 현재 Llama 응답을 기다립니다 (최대 180초).".into();
        }
        let source_canvas = self.view == View::Structure
            && self
                .document
                .as_ref()
                .and_then(|document| document.pages.get(self.selected_page))
                .is_some_and(|page| page.grid.is_some());
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(if source_canvas || self.view == View::Settings {
                        PANEL
                    } else {
                        BG
                    })
                    .inner_margin(if source_canvas {
                        0.0
                    } else if self.view == View::Settings {
                        24.0
                    } else {
                        14.0
                    }),
            )
            .show(ctx, |ui| {
                if source_canvas {
                    self.structure(ui);
                    return;
                }
                if self.view == View::Settings {
                    self.settings(ui);
                    return;
                }
                self.overview(ui);
                match self.view {
                    View::Diagram => self.diagram(ui),
                    View::Structure if self.document.is_some() => self.structure(ui),
                    View::Structure => self.empty(ui),
                    View::Settings => self.settings(ui),
                }
            });
    }
}

fn semibold_family() -> egui::FontFamily {
    egui::FontFamily::Name("Pretendard SemiBold".into())
}
fn semibold_font(size: f32) -> FontId {
    FontId::new(size, semibold_family())
}

fn card_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(PANEL)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(5.0)
        .inner_margin(12.0)
}
fn eyebrow(ui: &mut egui::Ui, label: &str, color: Color32) {
    ui.label(
        RichText::new(label)
            .size(11.5)
            .color(color)
            .family(semibold_family()),
    );
}
fn metadata_label(ui: &mut egui::Ui, label: &str, color: Color32) {
    ui.label(RichText::new(label).size(11.0).color(color));
}
fn woven_mark(ui: &mut egui::Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, size * 0.22, Color32::from_rgb(11, 16, 32));
    let area = |x: f32, y: f32, w: f32, h: f32| {
        egui::Rect::from_min_size(rect.min + Vec2::new(x, y) * size, Vec2::new(w, h) * size)
    };
    let mint = Color32::from_rgb(111, 228, 204);
    let violet = Color32::from_rgb(170, 164, 255);
    for x in [0.30, 0.57] {
        painter.rect_filled(area(x, 0.19, 0.10, 0.62), size * 0.045, mint);
    }
    for y in [0.32, 0.57] {
        painter.rect_filled(area(0.19, y, 0.62, 0.10), size * 0.045, violet);
    }
    painter.rect_filled(area(0.30, 0.27, 0.10, 0.20), 0.0, mint);
    painter.rect_filled(area(0.57, 0.52, 0.10, 0.20), 0.0, mint);
}

fn short_model(model: &str) -> String {
    let name = model.rsplit('/').next().unwrap_or(model);
    truncate(name, 25)
}
fn cardinality_label(value: &str) -> &str {
    match value {
        "many_to_one" => "N : 1",
        "one_to_many" => "1 : N",
        "one_to_one" => "1 : 1",
        "many_to_many" => "N : M",
        _ => value,
    }
}
fn column_name(mut column: u32) -> String {
    let mut letters = Vec::new();
    while column > 0 {
        column -= 1;
        letters.push((b'A' + (column % 26) as u8) as char);
        column /= 26;
    }
    letters.iter().rev().collect()
}
fn cell_name(row: u32, column: u32) -> String {
    format!("{}{row}", column_name(column))
}
fn range_name(bounds: Bounds) -> String {
    format!(
        "{}:{}",
        cell_name(bounds.top, bounds.left),
        cell_name(bounds.bottom, bounds.right)
    )
}
fn truncate(value: &str, len: usize) -> String {
    if value.chars().count() <= len {
        value.into()
    } else {
        format!(
            "{}…",
            value
                .chars()
                .take(len.saturating_sub(1))
                .collect::<String>()
        )
    }
}

fn fit_label(painter: &egui::Painter, text: &str, font: FontId, max_width: f32) -> String {
    if painter
        .layout_no_wrap(text.to_owned(), font.clone(), TEXT)
        .size()
        .x
        <= max_width
    {
        return text.to_owned();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let candidate = format!("{}…", chars.iter().collect::<String>());
        if painter
            .layout_no_wrap(candidate.clone(), font.clone(), TEXT)
            .size()
            .x
            <= max_width
        {
            return candidate;
        }
    }
    "…".into()
}
