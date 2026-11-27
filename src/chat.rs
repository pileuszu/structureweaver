//! Independent local-model conversation; document data stays read-only.
use crate::{
    domain::{Analysis, Document},
    llama::{ChatMessage, ChatRole, LlamaClient, LlamaConfig},
    panel_icons::{self, Icon},
};
use eframe::egui::{self, Color32, FontId, RichText, Stroke, Vec2};
use serde_json::{Value, json};
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const TEXT: Color32 = Color32::from_rgb(52, 68, 95);
const MUTED: Color32 = Color32::from_rgb(91, 107, 130);
const BORDER: Color32 = Color32::from_rgb(220, 227, 237);
const OUTGOING: Color32 = Color32::from_rgb(35, 39, 46);
const ACCENT: Color32 = Color32::from_rgb(0, 122, 86);
const WARM: Color32 = Color32::from_rgb(157, 101, 0);
const CONTEXT_LIMIT: usize = 24_000;

#[derive(Default)]
pub struct ChatPanel {
    collapsed: bool,
    scope: Option<String>,
    messages: Vec<ChatMessage>,
    draft: String,
    error: Option<String>,
    partial_context: bool,
    pending: Option<mpsc::Receiver<Result<String, String>>>,
    request_config: Option<(String, String)>,
    copied: Option<(usize, Instant)>,
    focus_composer: bool,
}

impl ChatPanel {
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        endpoint: &str,
        model: &str,
        document: Option<&Document>,
        analysis: Option<&Analysis>,
    ) {
        self.sync_document(document.map(|d| d.id.as_str()));
        if self.pending.is_some()
            && self
                .request_config
                .as_ref()
                .is_some_and(|(url, id)| url != endpoint || id != model)
        {
            self.pending = None;
            self.error = Some("연결 설정이 변경되었습니다. 질문을 다시 보내세요.".into());
        }
        self.poll();
        if self.pending.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        if let Some((_, copied_at)) = self.copied {
            let elapsed = copied_at.elapsed();
            if elapsed >= Duration::from_millis(1600) {
                self.copied = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(1600) - elapsed);
            }
        }
        let expanded_width = if ctx.screen_rect().width() >= 1200.0 {
            360.0
        } else {
            320.0
        };
        egui::SidePanel::right("agent-chat")
            .resizable(false)
            .exact_width(expanded_width)
            .frame(egui::Frame::NONE.fill(Color32::WHITE))
            .show_animated(ctx, !self.collapsed, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                panel_icons::panel_header(ui, |ui| {
                    if panel_icons::panel_button(ui, true, self.collapsed).clicked() {
                        self.collapsed = !self.collapsed;
                    }
                    if !self.collapsed {
                        panel_icons::title(ui, Icon::Chat, "에이전트 대화");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if panel_icons::icon_button(ui, Icon::Plus, "새 대화").clicked() {
                                self.reset();
                                self.focus_composer = true;
                            }
                        });
                    }
                });
                if self.collapsed {
                    return;
                }

                if let Some(document) = document {
                    egui::Frame::NONE
                        .inner_margin(egui::Margin::symmetric(14, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let (rect, _) =
                                    ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::hover());
                                panel_icons::paint_icon(ui.painter(), rect, Icon::File, MUTED);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&document.name)
                                            .size(13.5)
                                            .family(egui::FontFamily::Name(
                                                "Pretendard SemiBold".into(),
                                            ))
                                            .color(TEXT),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&document.name);
                            });
                        });
                }

                // The input grows upward while messages keep the remaining space.
                let input_width = (ui.available_width() - 30.0).max(80.0);
                let input_rows = ui
                    .painter()
                    .layout(
                        self.draft.clone(),
                        FontId::proportional(13.0),
                        TEXT,
                        input_width,
                    )
                    .rows
                    .len()
                    .clamp(1, 5);
                let input_height = input_rows as f32 * 20.0;
                let composer_height = input_height + 64.0;
                let body_height = (ui.available_height() - composer_height).max(60.0);
                let mut retry = false;
                egui::Frame::NONE
                    .inner_margin(egui::Margin::symmetric(14, 8))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        egui::ScrollArea::vertical()
                            .id_salt("agent-messages")
                            .max_height((body_height - 16.0).max(1.0))
                            .auto_shrink([false, false])
                            .stick_to_bottom(true)
                            .show(ui, |ui| {
                                if self.messages.is_empty() {
                                    ui.add_space(42.0);
                                    ui.vertical_centered(|ui| {
                                        let (rect, _) = ui.allocate_exact_size(
                                            Vec2::splat(28.0),
                                            egui::Sense::hover(),
                                        );
                                        panel_icons::paint_icon(
                                            ui.painter(),
                                            rect,
                                            Icon::Chat,
                                            MUTED,
                                        );
                                        ui.add_space(10.0);
                                        ui.label(
                                            RichText::new("문서와 대화하세요")
                                                .size(14.0)
                                                .family(egui::FontFamily::Name(
                                                    "Pretendard SemiBold".into(),
                                                ))
                                                .color(TEXT),
                                        );
                                        ui.add_space(4.0);
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(if document.is_some() {
                                                    "시트 구조나 테이블 관계를 물어보세요."
                                                } else {
                                                    "파일을 추가해 문서에 대해 질문해 보세요."
                                                })
                                                .size(13.0)
                                                .line_height(Some(20.0))
                                                .color(MUTED),
                                            )
                                            .wrap(),
                                        );
                                    });
                                }
                                for (index, message) in self.messages.iter().enumerate() {
                                    let copied = self
                                        .copied
                                        .is_some_and(|(copied_index, _)| copied_index == index);
                                    if message_view(ui, message, copied) {
                                        ui.ctx().copy_text(message.content.clone());
                                        self.copied = Some((index, Instant::now()));
                                    }
                                    ui.add_space(12.0);
                                }
                                if self.pending.is_some() {
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        ui.label(
                                            RichText::new("답변을 작성하고 있어요…")
                                                .size(12.0)
                                                .color(MUTED),
                                        );
                                    });
                                }
                                if self.partial_context {
                                    ui.add_space(8.0);
                                    ui.label(
                                        RichText::new("문서가 커서 일부 내용만 참고했습니다.")
                                            .size(11.5)
                                            .color(MUTED),
                                    );
                                }
                                if let Some(error) = &self.error {
                                    ui.add_space(10.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(error).size(12.0).color(WARM),
                                        )
                                        .wrap(),
                                    );
                                    if self
                                        .messages
                                        .last()
                                        .is_some_and(|m| m.role == ChatRole::User)
                                    {
                                        retry = ui
                                            .add_enabled(
                                                self.pending.is_none() && !model.trim().is_empty(),
                                                egui::Button::new("다시 시도"),
                                            )
                                            .clicked();
                                    }
                                }
                            });
                    });

                let mut send = false;
                egui::Frame::NONE
                    .inner_margin(egui::Margin::symmetric(4, 6))
                    .show(ui, |ui| {
                        let composer_id = ui.make_persistent_id("agent-composer");
                        let focused = ui.memory(|memory| memory.has_focus(composer_id));
                        egui::Frame::NONE
                            .fill(Color32::WHITE)
                            .stroke(Stroke::new(1.0_f32, if focused { ACCENT } else { BORDER }))
                            .corner_radius(8.0)
                            .inner_margin(egui::Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.spacing_mut().item_spacing.y = 6.0;
                                let input = egui::ScrollArea::vertical()
                                    .id_salt("agent-composer-scroll")
                                    .max_height(input_height)
                                    .min_scrolled_height(input_height)
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        ui.add(
                                            egui::TextEdit::multiline(&mut self.draft)
                                                .id(composer_id)
                                                .frame(false)
                                                .margin(0.0)
                                                .font(FontId::proportional(13.0))
                                                .text_color(TEXT)
                                                .hint_text("메시지를 입력하세요")
                                                .char_limit(2_000)
                                                .desired_rows(1)
                                                .desired_width(f32::INFINITY),
                                        )
                                    })
                                    .inner;
                                if self.focus_composer {
                                    input.request_focus();
                                    self.focus_composer = false;
                                }
                                let shortcut = input.has_focus()
                                    && ui.input_mut(|i| {
                                        i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter)
                                    });
                                let can_send = self.pending.is_none()
                                    && !model.trim().is_empty()
                                    && !self.draft.trim().is_empty();
                                send = shortcut && can_send;
                                ui.horizontal(|ui| {
                                    let model_width = (ui.available_width() - 36.0).max(1.0);
                                    let model_name = if model.trim().is_empty() {
                                        "모델 미선택"
                                    } else {
                                        model.rsplit('/').next().unwrap_or(model)
                                    };
                                    ui.add_sized(
                                        [model_width, 28.0],
                                        egui::Label::new(
                                            RichText::new(model_name).size(12.0).color(MUTED),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(
                                        if model.trim().is_empty() {
                                            "왼쪽 하단 설정에서 모델을 선택하세요."
                                        } else {
                                            model
                                        },
                                    );
                                    if send_button(ui, can_send).clicked() {
                                        send = true;
                                    }
                                });
                            });
                    });
                if send {
                    let content = std::mem::take(&mut self.draft).trim().to_owned();
                    self.messages.push(ChatMessage {
                        role: ChatRole::User,
                        content,
                    });
                    // Keep the visible conversation bounded as well as each model request.
                    if self.messages.len() > 100 {
                        self.messages.drain(..self.messages.len() - 100);
                        self.copied = None;
                    }
                }
                if send || retry {
                    self.request(ctx, endpoint, model, document, analysis);
                }
            });
        if self.collapsed {
            let position = ctx.available_rect().right_top() + Vec2::new(-38.0, 6.0);
            egui::Area::new(egui::Id::new("agent-chat-restore"))
                .order(egui::Order::Foreground)
                .movable(false)
                .fixed_pos(position)
                .show(ctx, |ui| {
                    egui::Frame::NONE
                        .fill(Color32::WHITE)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .corner_radius(6.0)
                        .inner_margin(3.0)
                        .show(ui, |ui| {
                            if panel_icons::panel_button(ui, true, true).clicked() {
                                self.collapsed = false;
                            }
                        });
                });
        }
    }

    fn sync_document(&mut self, id: Option<&str>) {
        if self.scope.as_deref() != id {
            self.reset();
            self.scope = id.map(str::to_owned);
        }
    }

    fn reset(&mut self) {
        // Dropping this receiver prevents an older document's answer appearing later.
        self.pending = None;
        self.request_config = None;
        self.messages.clear();
        self.draft.clear();
        self.error = None;
        self.partial_context = false;
        self.copied = None;
    }

    fn poll(&mut self) {
        let result = self.pending.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err("대화 작업이 종료되었습니다. 다시 시도하세요.".into()))
            }
        });
        if let Some(result) = result {
            self.pending = None;
            self.request_config = None;
            match result {
                Ok(content) => {
                    self.messages.push(ChatMessage {
                        role: ChatRole::Assistant,
                        content,
                    });
                    self.error = None;
                }
                Err(error) => self.error = Some(error),
            }
        }
    }

    fn request(
        &mut self,
        ctx: &egui::Context,
        endpoint: &str,
        model: &str,
        document: Option<&Document>,
        analysis: Option<&Analysis>,
    ) {
        let question = self
            .messages
            .last()
            .map(|m| m.content.as_str())
            .unwrap_or_default();
        let context = document_context(document, analysis, question);
        self.partial_context = context.partial;
        self.error = None;
        let history = recent_history(&self.messages);
        let config = LlamaConfig {
            base_url: endpoint.to_owned(),
            model: model.to_owned(),
            ..Default::default()
        };
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.request_config = Some((endpoint.to_owned(), model.to_owned()));
        let ctx = ctx.clone();
        thread::spawn(move || {
            let answer = LlamaClient::new(config)
                .and_then(|client| client.chat(&context.text, &history))
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send(answer);
            ctx.request_repaint();
        });
    }
}

fn message_view(ui: &mut egui::Ui, message: &ChatMessage, copied: bool) -> bool {
    let outgoing = message.role == ChatRole::User;
    let row_layout = if outgoing {
        egui::Layout::right_to_left(egui::Align::Center)
    } else {
        egui::Layout::left_to_right(egui::Align::Center)
    };
    ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 20.0), row_layout, |ui| {
        ui.set_min_height(20.0);
        ui.spacing_mut().item_spacing.x = 6.0;
        if outgoing {
            ui.label(RichText::new("나").size(11.5).color(MUTED));
        }
        let (dot, _) = ui.allocate_exact_size(Vec2::splat(6.0), egui::Sense::hover());
        ui.painter()
            .circle_filled(dot.center(), 2.5, if outgoing { MUTED } else { ACCENT });
        if !outgoing {
            ui.label(RichText::new("에이전트").size(11.5).color(MUTED));
        }
    });
    ui.add_space(2.0);
    let text = RichText::new(&message.content)
        .size(13.0)
        .line_height(Some(20.0))
        .color(if outgoing { Color32::WHITE } else { TEXT });
    if outgoing {
        let content_width = (ui.available_width() * 0.88 - 26.0).max(30.0);
        let galley = egui::WidgetText::RichText(text).into_galley(
            ui,
            Some(egui::TextWrapMode::Wrap),
            content_width,
            FontId::proportional(13.0),
        );
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), galley.size().y + 18.0),
            egui::Layout::right_to_left(egui::Align::Min),
            |ui| {
                egui::Frame::NONE
                    .fill(OUTGOING)
                    .corner_radius(15.0)
                    .inner_margin(egui::Margin::symmetric(13, 9))
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(galley).selectable(true));
                    });
            },
        );
    } else {
        ui.add(egui::Label::new(text).wrap().selectable(true));
    }
    ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 28.0), row_layout, |ui| {
        ui.set_min_height(28.0);
        let response = panel_icons::icon_button(
            ui,
            if copied { Icon::Check } else { Icon::Copy },
            if copied {
                "복사됨"
            } else {
                "메시지 복사"
            },
        );
        if copied {
            ui.label(RichText::new("복사됨").size(11.5).color(MUTED));
        }
        response.clicked()
    })
    .inner
}

fn send_button(ui: &mut egui::Ui, enabled: bool) -> egui::Response {
    ui.add_enabled_ui(enabled, |ui| {
        let (rect, response) = ui.allocate_exact_size(Vec2::splat(28.0), egui::Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), "메시지 보내기")
        });
        let fill = if !enabled {
            BORDER
        } else if response.hovered() {
            ACCENT
        } else {
            TEXT
        };
        ui.painter().circle_filled(rect.center(), 14.0, fill);
        panel_icons::paint_icon(
            ui.painter(),
            egui::Rect::from_center_size(rect.center(), Vec2::splat(18.0)),
            Icon::Send,
            Color32::WHITE,
        );
        if response.has_focus() {
            ui.painter()
                .circle_stroke(rect.center(), 16.0, Stroke::new(2.0_f32, ACCENT));
        }
        response.on_hover_text("보내기 · ⌘↵")
    })
    .inner
}

fn recent_history(messages: &[ChatMessage]) -> Vec<ChatMessage> {
    let mut bytes = 0;
    let mut recent = Vec::new();
    for message in messages.iter().rev().take(24) {
        // A failed request can leave consecutive user turns. Keep the latest one
        // so strict local chat templates still receive alternating roles.
        if recent
            .last()
            .is_some_and(|m: &ChatMessage| m.role == message.role)
        {
            continue;
        }
        let content = clip(&message.content, 8_000);
        if bytes + content.len() > 32_000 {
            break;
        }
        bytes += content.len();
        recent.push(ChatMessage {
            role: message.role,
            content,
        });
    }
    recent.reverse();
    if recent
        .first()
        .is_some_and(|m| m.role == ChatRole::Assistant)
    {
        recent.remove(0);
    }
    recent
}

struct ContextExcerpt {
    text: String,
    partial: bool,
}

impl ContextExcerpt {
    fn push(&mut self, record: Value) -> bool {
        let line = record.to_string();
        if self.text.len() + line.len() + 1 > CONTEXT_LIMIT - 160 {
            self.partial = true;
            false
        } else {
            self.text.push_str(&line);
            self.text.push('\n');
            true
        }
    }
}

fn clip(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit.saturating_sub('…'.len_utf8());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

fn document_context(
    document: Option<&Document>,
    analysis: Option<&Analysis>,
    question: &str,
) -> ContextExcerpt {
    let mut context = ContextExcerpt {
        text: String::new(),
        partial: false,
    };
    let Some(document) = document else {
        context.push(json!({"document":null,"note":"문서가 열려 있지 않습니다. 일반적인 질문에만 답하세요."}));
        return context;
    };
    context.push(json!({"document":clip(&document.name,256),"sheet_count":document.pages.len(),"analysis_available":analysis.is_some_and(|a| a.document.id == document.id)}));
    for page in &document.pages {
        if !context.push(json!({"sheet":clip(&page.name,256),"id":clip(&page.id,128),"hidden":page.hidden,"rows":page.grid.as_ref().map(|g|g.rows),"cols":page.grid.as_ref().map(|g|g.cols)})) { break; }
    }
    if let Some(analysis) = analysis.filter(|a| a.document.id == document.id) {
        for page in &analysis.pages {
            if !context.push(json!({"analysis_sheet":clip(&page.page_name,256),"state":page.state,"message":clip(&page.message,600)})) { break; }
        }
        for table in &analysis.tables {
            if context.text.len() > 8_000 {
                context.partial = true;
                break;
            }
            context.push(json!({"table":clip(&table.name,256),"sheet_id":clip(&table.page_id,128),"bounds":table.bounds,"column_header":table.column_header,"row_header":table.row_header,"data":table.data}));
        }
        for entity in &analysis.schema.entities {
            if context.text.len() > 10_000 {
                context.partial = true;
                break;
            }
            context.push(json!({"entity":clip(&entity.name,256),"id":clip(&entity.id,128),"rows":entity.row_count}));
            for attribute in &entity.attributes {
                if context.text.len() > 12_000 {
                    context.partial = true;
                    break;
                }
                context.push(json!({"entity_attribute":clip(&attribute.name,256),"type":attribute.data_type,"primary_key":attribute.primary_key,"nullable":attribute.nullable,"source":attribute.source}));
            }
        }
        for relation in &analysis.schema.relationships {
            if context.text.len() > 14_000 {
                context.partial = true;
                break;
            }
            context.push(json!({"relationship":{"from_entity":clip(&relation.from_entity,128),"from_attribute":clip(&relation.from_attribute,256),"to_entity":clip(&relation.to_entity,128),"to_attribute":clip(&relation.to_attribute,256),"cardinality":relation.cardinality,"status":relation.status,"confidence":relation.confidence,"evidence":clip(&relation.evidence,600)}}));
        }
    }
    let terms: Vec<_> = question
        .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
        .filter(|term| term.chars().count() >= 2)
        .take(12)
        .map(str::to_lowercase)
        .collect();
    let mut included = std::collections::HashSet::new();
    // Matching sheets/cells first; then leading rows provide header context.
    for relevant in [true, false] {
        let mut visited = 0;
        let mut searched_bytes = 0;
        let pass_limit = if relevant {
            CONTEXT_LIMIT - 8_000
        } else {
            CONTEXT_LIMIT - 160
        };
        for page in &document.pages {
            let Some(grid) = &page.grid else {
                continue;
            };
            let sheet_name = clip(&page.name, 256).to_lowercase();
            let sheet_matches = terms.iter().any(|term| sheet_name.contains(term));
            for cell in &grid.cells {
                visited += 1;
                if visited > 20_000
                    || searched_bytes >= 1_048_576
                    || context.text.len() >= pass_limit
                {
                    context.partial = true;
                    break;
                }
                if !cell.has_content() {
                    continue;
                }
                let key = (page.id.as_str(), cell.row, cell.col);
                if included.contains(&key) {
                    continue;
                }
                if relevant && !sheet_matches && cell.row > 8 {
                    let searchable = clip(&cell.value, 4_000).to_lowercase();
                    searched_bytes += searchable.len();
                    if !terms.iter().any(|term| searchable.contains(term)) {
                        continue;
                    }
                }
                let value = clip(&cell.value, 1000);
                let formula = cell.formula.as_deref().map(|f| clip(f, 600));
                context.partial |= value.len() < cell.value.len()
                    || cell
                        .formula
                        .as_ref()
                        .zip(formula.as_ref())
                        .is_some_and(|(a, b)| a.len() != b.len());
                if !context.push(json!({"cell":{"sheet":clip(&page.name,256),"row":cell.row,"col":cell.col,"value":value,"formula":formula}})) { break; }
                included.insert(key);
            }
            if visited > 20_000 || searched_bytes >= 1_048_576 || context.text.len() >= pass_limit {
                break;
            }
        }
        if context.text.len() > CONTEXT_LIMIT - 1_500 {
            break;
        }
    }
    let populated: usize = document
        .pages
        .iter()
        .filter_map(|p| p.grid.as_ref())
        .map(|g| g.cells.len())
        .sum();
    context.partial |= included.len() < populated;
    context.text.push_str(&json!({"context_is_partial":context.partial,"included_cells":included.len(),"note":"발췌에 없는 값이나 관계를 추측하지 마세요."}).to_string());
    context
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_is_bounded_source_only_and_does_not_mutate_the_document() {
        let analysis: Analysis =
            serde_json::from_str(include_str!("../docs/verification/live-demo/analysis.json"))
                .unwrap();
        let mut document = analysis.document.clone();
        let grid = document.pages[0].grid.as_mut().unwrap();
        grid.cells[0].value = "비공개 데이터 ".repeat(50_000);
        grid.cells[0].style.font_name = Some("STYLE_MUST_NOT_BE_SENT".repeat(5_000));
        let original = serde_json::to_value(&document).unwrap();
        let context = document_context(Some(&document), Some(&analysis), "Customers 구조");
        assert!(context.text.len() <= CONTEXT_LIMIT);
        assert!(context.partial);
        assert!(!context.text.contains("STYLE_MUST_NOT_BE_SENT"));
        assert!(context.text.contains("\"row\":1"));
        assert!(context.text.contains("\"primary_key\":true"));
        for line in context.text.lines() {
            serde_json::from_str::<Value>(line).unwrap();
        }
        assert_eq!(serde_json::to_value(&document).unwrap(), original);
    }

    #[test]
    fn history_keeps_latest_question_with_utf8_and_a_bounded_budget() {
        let messages: Vec<_> = (0..80)
            .map(|i| ChatMessage {
                role: if i % 2 == 0 {
                    ChatRole::Assistant
                } else {
                    ChatRole::User
                },
                content: if i == 79 {
                    "마지막 질문".into()
                } else {
                    "한글".repeat(5_000)
                },
            })
            .collect();
        let recent = recent_history(&messages);
        assert_eq!(recent.last().unwrap().content, "마지막 질문");
        assert_eq!(recent.first().unwrap().role, ChatRole::User);
        assert!(recent.len() <= 24);
        assert!(recent.iter().all(|m| m.content.len() <= 8_000));
        assert!(recent.iter().map(|m| m.content.len()).sum::<usize>() <= 32_000);
    }

    #[test]
    fn exhausted_search_still_includes_a_bounded_fallback_excerpt() {
        use crate::domain::Cell;
        let analysis: Analysis =
            serde_json::from_str(include_str!("../docs/verification/live-demo/analysis.json"))
                .unwrap();
        let mut document = analysis.document;
        document.pages.truncate(1);
        let grid = document.pages[0].grid.as_mut().unwrap();
        grid.cells = (10..610)
            .map(|row| Cell {
                row,
                col: 1,
                value: "x".repeat(4_000),
                ..Default::default()
            })
            .collect();
        let context = document_context(Some(&document), None, "절대일치하지않는질문");
        assert!(context.partial);
        assert!(context.text.len() <= CONTEXT_LIMIT);
        assert!(
            context.text.contains("\"row\":10"),
            "fallback must survive exhausted keyword search"
        );
        assert!(!context.text.contains("\"row\":609"));
        for line in context.text.lines() {
            serde_json::from_str::<Value>(line).unwrap();
        }
    }

    #[test]
    fn switching_documents_discards_old_responses_even_while_collapsed() {
        let mut panel = ChatPanel {
            collapsed: true,
            ..Default::default()
        };
        panel.sync_document(Some("old"));
        let (tx, rx) = mpsc::channel();
        panel.pending = Some(rx);
        panel.messages.push(ChatMessage {
            role: ChatRole::User,
            content: "old question".into(),
        });
        panel.sync_document(Some("new"));
        assert!(tx.send(Ok("old answer".into())).is_err());
        panel.poll();
        assert!(panel.collapsed);
        assert!(panel.pending.is_none());
        assert!(panel.messages.is_empty());
    }
}
