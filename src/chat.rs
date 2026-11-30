//! Independent local-model conversation; document data stays read-only.
use crate::{
    chat_attachments::{Attachment, MAX_ATTACHMENTS},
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

pub struct ChatModelConfig<'a> {
    pub endpoint: &'a str,
    pub selected: &'a mut String,
    pub available: &'a [String],
    pub refreshing: bool,
    pub analyzing: bool,
    pub cancelling: bool,
}

#[derive(Default)]
pub struct ChatActions {
    pub refresh_models: bool,
    pub run_skill: Option<crate::skills::SkillId>,
    pub cancel: bool,
}

type AttachmentResults = Vec<Result<Attachment, String>>;

const MAX_PROGRESS_STEPS: usize = 8;

struct AnalysisActivity {
    message_index: usize,
    steps: Vec<crate::skills::SkillProgress>,
    omitted_steps: usize,
}

impl AnalysisActivity {
    fn content(&self, running: bool) -> String {
        let mut text = if running {
            format!(
                "{} 스킬을 실행하고 있어요.",
                crate::skills::WORKBOOK_ANALYSIS.name
            )
        } else {
            format!("{} 스킬 실행 기록", crate::skills::WORKBOOK_ANALYSIS.name)
        };
        if self.omitted_steps > 0 {
            text.push_str(&format!("\n앞선 진행 항목 {}개 생략", self.omitted_steps));
        }
        if self.steps.is_empty() {
            text.push_str("\n로컬 모델에 연결을 요청했습니다.");
        } else {
            for step in &self.steps {
                text.push_str("\n• ");
                text.push_str(&step.message);
            }
        }
        text
    }
}

#[derive(Default)]
pub struct ChatPanel {
    collapsed: bool,
    scope: Option<String>,
    analysis_scope: Option<String>,
    analysis_activity: Option<AnalysisActivity>,
    messages: Vec<ChatMessage>,
    draft: String,
    error: Option<String>,
    partial_context: bool,
    pending: Option<mpsc::Receiver<Result<String, String>>>,
    request_config: Option<(String, String)>,
    copied: Option<(usize, Instant)>,
    focus_composer: bool,
    attachments: Vec<Attachment>,
    attachment_job: Option<mpsc::Receiver<AttachmentResults>>,
    attachment_error: Option<String>,
    conversation_pruned: bool,
    scroll_to_latest: bool,
}

impl ChatPanel {
    /// An analysis preset is a user turn, executed by the analysis worker rather than chat.
    pub fn begin_analysis(&mut self, document: &Document) -> bool {
        self.sync_document(Some(&document.id));
        if self.pending.is_some() || self.analysis_scope.is_some() {
            return false;
        }
        self.messages.push(ChatMessage {
            role: ChatRole::User,
            content: crate::skills::WORKBOOK_ANALYSIS.preset.into(),
            attachments: vec![],
        });
        let activity = AnalysisActivity {
            message_index: self.messages.len(),
            steps: vec![],
            omitted_steps: 0,
        };
        self.messages.push(ChatMessage {
            role: ChatRole::Assistant,
            content: activity.content(true),
            attachments: vec![],
        });
        self.analysis_activity = Some(activity);
        self.analysis_scope = Some(document.id.clone());
        self.error = None;
        self.partial_context = false;
        self.copied = None;
        self.collapsed = false;
        self.scroll_to_latest = true;
        self.trim_conversation();
        true
    }

    /// A stage updates its existing activity row instead of adding another chat message.
    pub fn update_analysis_progress(&mut self, mut progress: crate::skills::SkillProgress) {
        if self.analysis_scope.is_none() || self.analysis_scope != self.scope {
            return;
        }
        let Some(activity) = &mut self.analysis_activity else {
            return;
        };
        progress.message = clip(&progress.message, 300);
        if let Some(step) = activity
            .steps
            .iter_mut()
            .find(|step| step.key == progress.key)
        {
            step.message = progress.message;
        } else {
            activity.steps.push(progress);
            if activity.steps.len() > MAX_PROGRESS_STEPS {
                activity.steps.remove(0);
                activity.omitted_steps += 1;
            }
        }
        if let Some(message) = self.messages.get_mut(activity.message_index) {
            message.content = activity.content(true);
        }
    }

    /// Only an active request may receive a result; resets discard stale completions.
    pub fn finish_analysis(&mut self, content: String) {
        let Some(scope) = self.analysis_scope.take() else {
            return;
        };
        if self.scope.as_deref() != Some(scope.as_str()) {
            self.analysis_activity = None;
            return;
        }
        if let Some(activity) = self.analysis_activity.take()
            && let Some(message) = self.messages.get_mut(activity.message_index)
        {
            message.content = activity.content(false);
        }
        self.messages.push(ChatMessage {
            role: ChatRole::Assistant,
            content,
            attachments: vec![],
        });
        self.scroll_to_latest = true;
        self.trim_conversation();
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        config: ChatModelConfig<'_>,
        document: Option<&Document>,
        analysis: Option<&Analysis>,
    ) -> ChatActions {
        let ChatModelConfig {
            endpoint,
            selected: model,
            available: models,
            refreshing,
            analyzing,
            cancelling,
        } = config;
        let mut actions = ChatActions::default();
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
        self.poll_attachments();
        if self.pending.is_some() || self.attachment_job.is_some() {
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
            .resizable(false).exact_width(expanded_width)
            .frame(egui::Frame::NONE.fill(Color32::WHITE))
            .show_animated(ctx, !self.collapsed, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                panel_icons::panel_header(ui, |ui| {
                    if panel_icons::panel_button(ui, true, false).clicked() { self.collapsed = true; }
                    panel_icons::title(ui, "에이전트 대화");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add_enabled_ui(!analyzing, |ui| panel_icons::icon_button(ui, Icon::NewChat, "새 대화")).inner.clicked() {
                            self.reset(); self.focus_composer = true;
                        }
                    });
                });
                if self.collapsed { return; }
                if let Some(document) = document {
                    egui::Frame::NONE.inner_margin(egui::Margin::symmetric(14, 8)).show(ui, |ui| {
                        ui.add_sized([ui.available_width(),28.0], egui::Label::new(RichText::new(&document.name).size(12.5)
                            .family(egui::FontFamily::Name("Pretendard SemiBold".into())).color(TEXT))
                            .truncate()).on_hover_text(&document.name);
                    });
                }

                // The composer owns its margins. The message viewport gets all remaining height.
                let input_width = (ui.available_width() - 54.0).max(80.0);
                let input_rows = ui.painter().layout(self.draft.clone(), FontId::proportional(13.0), TEXT, input_width)
                    .rows.len().clamp(2, 5);
                let input_height = input_rows as f32 * 20.0;
                let attachment_height = self.attachments.len() as f32 * 32.0;
                let loading_height = if self.attachment_job.is_some() { 28.0 } else { 0.0 };
                let error_galley = self.attachment_error.as_ref().map(|error| ui.painter().layout(
                    clip(error, 240), FontId::proportional(11.5), WARM, input_width));
                let error_height = error_galley.as_ref().map_or(0.0, |galley| galley.size().y + 8.0);
                // 14px sides/bottom, 8px top; 12x10 inner padding, 1px stroke, 8px row gap, 28px controls.
                let composer_height = input_height + 80.0 + attachment_height + loading_height + error_height;
                let body_height = (ui.available_height() - composer_height).max(1.0);
                let mut retry = false;
                ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), body_height),
                    egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_min_height(body_height);
                    if self.messages.is_empty() && (self.error.is_none() || analyzing) {
                        let help = if analyzing {
                            if cancelling { "현재 요청을 마친 뒤 분석을 중단합니다." }
                            else { "모든 시트에서 표와 관계를 확인하고 있습니다." }
                        } else if document.is_some() { "시트 구조나 테이블 관계를 물어보세요." }
                        else { "파일을 첨부하거나 문서를 열어 질문해 보세요." };
                        let help_height = ui.painter().layout(help.into(), FontId::proportional(13.0), MUTED,
                            (ui.available_width() - 28.0).max(1.0)).size().y;
                        let action_height = if analyzing || document.is_some() { 48.0 } else { 0.0 };
                        let progress_height = if analyzing { 30.0 } else { 0.0 };
                        let block_height = 26.0 + help_height + action_height + progress_height;
                        egui::ScrollArea::vertical().id_salt("agent-empty")
                            .max_height(body_height).min_scrolled_height(1.0).auto_shrink([false, false])
                            .show(ui, |ui| {
                            ui.add_space(((body_height - block_height) / 2.0).max(0.0));
                            egui::Frame::NONE.inner_margin(egui::Margin::symmetric(14, 0)).show(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    if analyzing {
                                        ui.add(egui::Spinner::new().size(20.0));
                                        ui.add_space(10.0);
                                    }
                                    ui.label(RichText::new(if analyzing { "전체 시트를 분석하고 있어요" } else { "문서와 대화하세요" })
                                        .size(14.0).line_height(Some(20.0))
                                        .family(egui::FontFamily::Name("Pretendard SemiBold".into())).color(TEXT));
                                    ui.add_space(6.0);
                                    ui.add(egui::Label::new(RichText::new(help).size(13.0).color(MUTED)).wrap());
                                    if analyzing {
                                        ui.add_space(14.0);
                                        actions.cancel = analysis_button(ui, if cancelling { "취소 요청 중…" } else { "분석 취소" }, !cancelling, false).clicked();
                                    } else if document.is_some() {
                                        ui.add_space(14.0);
                                        if analysis_button(ui, if analysis.is_some() { "전체 시트 다시 분석" } else { "전체 시트 분석 시작" },
                                            !refreshing && self.pending.is_none() && self.analysis_scope.is_none() && !model.trim().is_empty(), false)
                                            .on_hover_text("모든 시트를 분석해 테이블과 ERD를 생성합니다.").clicked() {
                                            actions.run_skill = Some(crate::skills::WORKBOOK_ANALYSIS.id);
                                        }
                                    }
                                });
                            });
                        });
                    } else {
                        egui::Frame::NONE.inner_margin(egui::Margin::symmetric(14, 8)).show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            egui::ScrollArea::vertical().id_salt("agent-messages")
                                .max_height((body_height - 16.0).max(1.0)).min_scrolled_height(1.0).auto_shrink([false, false])
                                .stick_to_bottom(true).show(ui, |ui| {
                                for (index, message) in self.messages.iter().enumerate() {
                                    let copied = self.copied.is_some_and(|(i, _)| i == index);
                                    if message_view(ui, message, copied) {
                                        ui.ctx().copy_text(message.content.clone());
                                        self.copied = Some((index, Instant::now()));
                                    }
                                    ui.add_space(12.0);
                                }
                                if self.pending.is_some() {
                                    ui.horizontal(|ui| { ui.spinner(); ui.label(RichText::new("답변을 작성하고 있어요…").size(12.0).color(MUTED)); });
                                }
                                if self.partial_context {
                                    ui.add_space(8.0);
                                    ui.label(RichText::new("문서·첨부·이전 대화의 일부만 참고했습니다.").size(11.5).color(MUTED));
                                }
                                if let Some(error) = &self.error {
                                    ui.add_space(10.0);
                                    ui.add(egui::Label::new(RichText::new(error).size(12.0).color(WARM)).wrap());
                                    if self.messages.last().is_some_and(|m| m.role == ChatRole::User) {
                                        retry = ui.add_enabled(!analyzing && self.pending.is_none() && !model.trim().is_empty(), egui::Button::new("다시 시도")).clicked();
                                    }
                                }
                                if analyzing {
                                    ui.add_space(10.0);
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        ui.label(RichText::new(if cancelling { "분석 취소를 기다리고 있어요." } else { "스킬 실행 중…" }).size(12.0).color(MUTED));
                                    });
                                    actions.cancel = analysis_button(ui, if cancelling { "취소 요청 중…" } else { "분석 취소" }, !cancelling, true).clicked();
                                } else if document.is_some() {
                                    ui.add_space(10.0);
                                    if analysis_button(ui, if analysis.is_some() { "전체 시트 다시 분석" } else { "전체 시트 분석 시작" },
                                        !refreshing && self.pending.is_none() && self.analysis_scope.is_none() && !model.trim().is_empty(), true)
                                        .on_hover_text("모든 시트를 분석해 테이블과 ERD를 생성합니다.").clicked() {
                                        actions.run_skill = Some(crate::skills::WORKBOOK_ANALYSIS.id);
                                    }
                                }
                                if self.scroll_to_latest {
                                    ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
                                    self.scroll_to_latest = false;
                                }
                            });
                        });
                    }
                });

                let mut send = false;
                let mut pick_attachments = false;
                egui::Frame::NONE.inner_margin(egui::Margin { left:14, right:14, top:8, bottom:14 }).show(ui, |ui| {
                    let composer_id = ui.make_persistent_id("agent-composer");
                    let focused = ui.memory(|memory| memory.has_focus(composer_id));
                    egui::Frame::NONE.fill(Color32::WHITE)
                        .stroke(Stroke::new(1.0_f32, if focused { ACCENT } else { BORDER }))
                        .corner_radius(10.0).inner_margin(egui::Margin::symmetric(12, 10)).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let mut remove = None;
                        for (index, attachment) in self.attachments.iter().enumerate() {
                            if attachment_chip(ui, attachment, true) { remove = Some(index); }
                            ui.add_space(4.0);
                        }
                        if let Some(index) = remove { self.attachments.remove(index); self.attachment_error = None; }
                        if self.attachment_job.is_some() {
                            ui.allocate_ui_with_layout(Vec2::new(ui.available_width(),20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                ui.spinner(); ui.label(RichText::new("첨부 파일 읽는 중…").size(11.5).color(MUTED));
                            });
                            ui.add_space(8.0);
                        }
                        if let Some(galley) = error_galley {
                            ui.add(egui::Label::new(galley)); ui.add_space(8.0);
                        }
                        let input = egui::ScrollArea::vertical().id_salt("agent-composer-scroll")
                            .max_height(input_height).min_scrolled_height(input_height).auto_shrink([false,false])
                            .show(ui, |ui| ui.add(egui::TextEdit::multiline(&mut self.draft).id(composer_id)
                                .frame(false).margin(0.0).font(FontId::proportional(13.0)).text_color(TEXT)
                                .hint_text("에이전트에게 메시지 보내기").char_limit(2_000).desired_rows(2)
                                .desired_width(f32::INFINITY))).inner;
                        if self.focus_composer { input.request_focus(); self.focus_composer = false; }
                        let shortcut = input.has_focus() && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
                        let can_send = !analyzing && self.analysis_scope.is_none() && self.pending.is_none() && self.attachment_job.is_none()
                            && !model.trim().is_empty() && (!self.draft.trim().is_empty() || !self.attachments.is_empty());
                        send = shortcut && can_send;
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            pick_attachments = ui.add_enabled_ui(self.attachment_job.is_none() && self.attachments.len() < MAX_ATTACHMENTS, |ui|
                                panel_icons::icon_button(ui, Icon::Plus, "파일 첨부")
                                    .on_hover_text("Excel · 텍스트 · CSV · PNG · JPEG / 최대 4개").clicked()).inner;
                            let model_width = (ui.available_width() - 36.0).max(60.0);
                            ui.add_enabled_ui(self.pending.is_none() && !refreshing, |ui| {
                                actions.refresh_models |= model_selector(ui, model, models, model_width);
                            });
                            if send_button(ui, can_send).clicked() { send = true; }
                        });
                    });
                });
                if pick_attachments { self.pick_attachments(ctx); }
                if send {
                    let mut content = std::mem::take(&mut self.draft).trim().to_owned();
                    if content.is_empty() { content = "첨부 파일의 내용을 요약해 주세요.".into(); }
                    self.messages.push(ChatMessage { role: ChatRole::User, content,
                        attachments: std::mem::take(&mut self.attachments) });
                    self.attachment_error = None;
                    self.trim_conversation();
                }
                if send || retry { self.request(ctx, endpoint, model, document, analysis); }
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
        actions
    }

    fn pick_attachments(&mut self, ctx: &egui::Context) {
        let Some(paths) = rfd::FileDialog::new()
            .set_title("대화에 파일 첨부")
            .add_filter(
                "지원하는 파일",
                &[
                    "xlsx", "xlsm", "txt", "md", "csv", "tsv", "json", "png", "jpg", "jpeg",
                ],
            )
            .pick_files()
        else {
            return;
        };
        if paths.len() + self.attachments.len() > MAX_ATTACHMENTS {
            self.attachment_error = Some("첨부는 한 메시지에 최대 4개까지 가능합니다.".into());
            return;
        }
        self.attachment_error = None;
        let (tx, rx) = mpsc::channel();
        self.attachment_job = Some(rx);
        let ctx = ctx.clone();
        thread::spawn(move || {
            let results = paths
                .into_iter()
                .map(|path| {
                    crate::chat_attachments::load(&path).map_err(|error| format!("{error:#}"))
                })
                .collect();
            let _ = tx.send(results);
            ctx.request_repaint();
        });
    }

    fn poll_attachments(&mut self) {
        let result = self
            .attachment_job
            .as_ref()
            .and_then(|rx| match rx.try_recv() {
                Ok(results) => Some(results),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(vec![Err("첨부 파일 읽기가 중단되었습니다.".into())])
                }
            });
        if let Some(results) = result {
            self.attachment_job = None;
            let mut errors = Vec::new();
            for result in results {
                match result {
                    Ok(attachment) if self.attachments.len() < MAX_ATTACHMENTS => {
                        self.attachments.push(attachment)
                    }
                    Ok(_) => errors.push("첨부는 최대 4개까지 가능합니다.".into()),
                    Err(error) => errors.push(error),
                }
            }
            self.attachment_error = if errors.is_empty() {
                None
            } else {
                Some(errors.join("\n"))
            };
            self.focus_composer = true;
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
        self.analysis_scope = None;
        self.analysis_activity = None;
        self.request_config = None;
        self.messages.clear();
        self.draft.clear();
        self.attachments.clear();
        self.conversation_pruned = false;
        self.attachment_job = None;
        self.attachment_error = None;
        self.error = None;
        self.partial_context = false;
        self.copied = None;
        self.scroll_to_latest = false;
    }

    fn trim_conversation(&mut self) {
        let mut image_bytes: usize = self
            .messages
            .iter()
            .flat_map(|m| &m.attachments)
            .map(Attachment::image_len)
            .sum();
        while self.messages.len() > 100 || image_bytes > 24 * 1024 * 1024 {
            let removed = self.messages.remove(0);
            if let Some(activity) = &mut self.analysis_activity {
                if let Some(index) = activity.message_index.checked_sub(1) {
                    activity.message_index = index;
                } else {
                    self.analysis_activity = None;
                }
            }
            image_bytes -= removed
                .attachments
                .iter()
                .map(Attachment::image_len)
                .sum::<usize>();
            self.conversation_pruned = true;
            self.copied = None;
        }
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
                        attachments: vec![],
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
        self.error = None;
        // A completed skill has an activity record followed by its result.
        // Send the result as the assistant turn; omitting UI progress is not lost evidence.
        let context_messages: Vec<_> = self
            .messages
            .iter()
            .enumerate()
            .filter(|(index, message)| {
                !(message.role == ChatRole::Assistant
                    && self
                        .messages
                        .get(index + 1)
                        .is_some_and(|next| next.role == ChatRole::Assistant))
            })
            .map(|(_, message)| message.clone())
            .collect();
        let history = recent_history(&context_messages);
        self.partial_context = context.partial
            || self.conversation_pruned
            || history.len() < context_messages.len()
            || history.iter().map(|m| m.content.len()).sum::<usize>()
                < context_messages
                    .iter()
                    .map(|m| m.content.len())
                    .sum::<usize>()
            || history
                .iter()
                .flat_map(|m| &m.attachments)
                .any(|a| a.truncated);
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

fn attachment_chip(ui: &mut egui::Ui, attachment: &Attachment, removable: bool) -> bool {
    let mut removed = false;
    egui::Frame::NONE
        .fill(Color32::from_rgb(247, 249, 252))
        .corner_radius(6.0)
        .inner_margin(egui::Margin::symmetric(6, 0))
        .show(ui, |ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), 28.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let width =
                        (ui.available_width() - if removable { 32.0 } else { 0.0 }).max(1.0);
                    let label = if attachment.truncated {
                        format!("{} · 일부 발췌", attachment.name)
                    } else {
                        attachment.name.clone()
                    };
                    ui.add_sized(
                        [width, 28.0],
                        egui::Label::new(RichText::new(label).size(11.5).color(MUTED)).truncate(),
                    )
                    .on_hover_text(format!(
                        "{}{}",
                        attachment.name,
                        if attachment.truncated {
                            "\n문서가 길어 일부 내용만 전달합니다."
                        } else {
                            ""
                        }
                    ));
                    if removable {
                        removed = panel_icons::icon_button(
                            ui,
                            Icon::Close,
                            &format!("{} 첨부 삭제", attachment.name),
                        )
                        .clicked();
                    }
                },
            );
        });
    removed
}

fn analysis_button(ui: &mut egui::Ui, label: &str, enabled: bool, compact: bool) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(
            RichText::new(label)
                .size(if compact { 12.0 } else { 13.0 })
                .color(ACCENT),
        )
        .fill(Color32::WHITE)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(6.0)
        .min_size(Vec2::new(0.0, if compact { 28.0 } else { 34.0 })),
    )
}

fn model_selector(ui: &mut egui::Ui, selected: &mut String, models: &[String], width: f32) -> bool {
    let mut refresh = false;
    ui.allocate_ui_with_layout(
        Vec2::new(width, 28.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_width(width);
            ui.spacing_mut().button_padding = Vec2::new(4.0, 4.0);
            ui.spacing_mut().interact_size.y = 28.0;
            let visuals = &mut ui.visuals_mut().widgets.inactive;
            visuals.bg_fill = Color32::TRANSPARENT;
            visuals.weak_bg_fill = Color32::TRANSPARENT;
            visuals.bg_stroke = Stroke::NONE;
            ui.visuals_mut().widgets.hovered.bg_stroke = Stroke::NONE;
            ui.visuals_mut().widgets.active.bg_stroke = Stroke::NONE;
            let response = egui::ComboBox::from_id_salt("chat-model-selector")
                .width(width)
                .height(250.0)
                .selected_text(
                    RichText::new(if selected.is_empty() {
                        "모델 선택"
                    } else {
                        selected.as_str()
                    })
                    .font(FontId::proportional(12.5))
                    .color(MUTED),
                )
                .truncate()
                .icon(|ui, rect, _, _, _| {
                    panel_icons::paint_icon(
                        ui.painter(),
                        egui::Rect::from_center_size(rect.center(), Vec2::splat(18.0)),
                        Icon::ChevronDown,
                        MUTED,
                    )
                })
                .show_ui(ui, |ui| {
                    ui.set_min_width(width.max(220.0));
                    ui.set_max_width(320.0);
                    let mut choices = models.to_vec();
                    if !selected.is_empty() && !choices.contains(selected) {
                        choices.insert(0, selected.clone());
                    }
                    if choices.is_empty() {
                        ui.label(
                            RichText::new("Llama 모델 목록을 불러오세요.")
                                .size(12.0)
                                .color(MUTED),
                        );
                    }
                    for model in choices {
                        let current = *selected == model;
                        let label = RichText::new(&model).size(12.5).color(if current {
                            ACCENT
                        } else {
                            TEXT
                        });
                        if ui
                            .add(
                                egui::Button::new(if current { label.underline() } else { label })
                                    .frame(false)
                                    .wrap_mode(egui::TextWrapMode::Truncate)
                                    .min_size(Vec2::new(ui.available_width(), 28.0)),
                            )
                            .on_hover_text(&model)
                            .clicked()
                        {
                            *selected = model;
                            ui.memory_mut(|memory| memory.close_popup());
                        }
                    }
                    ui.separator();
                    if ui
                        .add(egui::Button::new("모델 목록 새로고침").frame(false))
                        .clicked()
                    {
                        refresh = true;
                        ui.memory_mut(|memory| memory.close_popup());
                    }
                })
                .response;
            response.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::ComboBox,
                    ui.is_enabled(),
                    format!(
                        "모델 선택: {}",
                        if selected.is_empty() {
                            "미선택"
                        } else {
                            selected.as_str()
                        }
                    ),
                )
            });
            response.on_hover_text(if selected.is_empty() {
                "Llama 모델 선택"
            } else {
                selected
            });
        },
    );
    refresh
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
    for attachment in &message.attachments {
        attachment_chip(ui, attachment, false);
        ui.add_space(4.0);
    }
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
    let mut attachment_text = 0;
    let mut image_bytes = 0;
    let mut attachment_count = 0;
    let mut recent: Vec<ChatMessage> = Vec::new();
    for message in messages.iter().rev().take(24) {
        if recent.last().is_some_and(|m| m.role == message.role) {
            continue;
        }
        let text_size: usize = message.attachments.iter().map(Attachment::text_len).sum();
        let image_size: usize = message.attachments.iter().map(Attachment::image_len).sum();
        // Reserve at least 8KB for the latest question and preceding turn text.
        if attachment_text + text_size > 24_000
            || image_bytes + image_size > 8 * 1024 * 1024
            || attachment_count + message.attachments.len() > 8
        {
            break;
        }
        attachment_text += text_size;
        image_bytes += image_size;
        attachment_count += message.attachments.len();
        recent.push(message.clone());
    }
    if recent.last().is_some_and(|m| m.role == ChatRole::Assistant) {
        recent.pop();
    }
    // Preserve attachment data on follow-up questions; shorten older prose first.
    let mut budget = 32_000 - attachment_text;
    let count = recent.len();
    for (index, message) in recent.iter_mut().enumerate() {
        let remaining = count - index;
        let allowance = if index == 0 {
            budget
                .saturating_sub(3 * remaining.saturating_sub(1))
                .min(8_000)
        } else {
            (budget / remaining).min(8_000)
        };
        message.content = clip(&message.content, allowance);
        budget -= message.content.len();
    }
    recent.reverse();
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

    fn analysis_document() -> Document {
        serde_json::from_str::<Analysis>(include_str!(
            "../docs/verification/live-demo/analysis.json"
        ))
        .unwrap()
        .document
    }

    #[test]
    fn analysis_preset_records_one_user_turn_without_consuming_composer() {
        use crate::chat_attachments::AttachmentContent;
        let document = analysis_document();
        let mut panel = ChatPanel::default();
        panel.sync_document(Some(&document.id));
        panel.draft = "분석 다음에 물어볼 질문".into();
        panel.attachments.push(Attachment {
            name: "notes.txt".into(),
            content: AttachmentContent::Text("아직 보내지 않은 첨부".into()),
            truncated: false,
        });
        panel.collapsed = true;
        panel.error = Some("이전 요청 오류".into());

        assert!(panel.begin_analysis(&document));
        assert!(
            !panel.begin_analysis(&document),
            "one active worker gets one user turn"
        );
        assert_eq!(panel.messages.len(), 2);
        assert_eq!(panel.messages[0].role, ChatRole::User);
        assert_eq!(
            panel.messages[0].content,
            crate::skills::WORKBOOK_ANALYSIS.preset
        );
        assert!(panel.messages[0].attachments.is_empty());
        assert_eq!(panel.messages[1].role, ChatRole::Assistant);
        assert_eq!(panel.draft, "분석 다음에 물어볼 질문");
        assert_eq!(panel.attachments.len(), 1);
        assert_eq!(panel.attachments[0].name, "notes.txt");
        assert!(
            panel.pending.is_none(),
            "the preset must not send a second chat request"
        );
        assert!(panel.error.is_none());
        assert!(!panel.collapsed);
    }

    #[test]
    fn analysis_results_are_assistant_turns_and_ignore_duplicate_or_reset_completions() {
        let document = analysis_document();
        let mut panel = ChatPanel::default();
        assert!(panel.begin_analysis(&document));
        panel.sync_document(Some(&document.id));
        panel.finish_analysis("테이블 2개와 ERD 초안을 만들었습니다.".into());
        panel.finish_analysis("중복 완료".into());
        assert_eq!(panel.messages.len(), 3);
        assert!(panel.messages[1].content.contains("스킬 실행 기록"));
        assert!(!panel.messages[1].content.contains("실행하고 있어요"));
        assert_eq!(panel.messages[2].role, ChatRole::Assistant);
        assert_eq!(
            panel.messages[2].content,
            "테이블 2개와 ERD 초안을 만들었습니다."
        );

        assert!(panel.begin_analysis(&document));
        panel.finish_analysis("분석을 취소했습니다.".into());
        assert_eq!(panel.messages.len(), 6);
        assert_eq!(panel.messages[5].content, "분석을 취소했습니다.");
        assert_eq!(panel.messages[5].role, ChatRole::Assistant);
        assert!(panel.messages[4].content.contains("스킬 실행 기록"));

        assert!(panel.begin_analysis(&document));
        panel.reset();
        panel.finish_analysis("새 대화 이전의 결과".into());
        assert!(panel.messages.is_empty());

        assert!(panel.begin_analysis(&document));
        panel.sync_document(Some("another-document"));
        panel.finish_analysis("다른 문서의 결과".into());
        assert!(panel.messages.is_empty());
    }

    #[test]
    fn analysis_preset_waits_for_pending_chat_without_changing_its_history() {
        let document = analysis_document();
        let mut panel = ChatPanel::default();
        panel.sync_document(Some(&document.id));
        panel.messages.push(ChatMessage {
            role: ChatRole::User,
            content: "기존 질문".into(),
            attachments: vec![],
        });
        let (tx, rx) = mpsc::channel();
        panel.pending = Some(rx);
        assert!(!panel.begin_analysis(&document));
        assert_eq!(panel.messages.len(), 1);
        assert!(panel.analysis_scope.is_none());
        tx.send(Ok("기존 답변".into())).unwrap();
        panel.poll();
        assert!(panel.begin_analysis(&document));
        assert_eq!(panel.messages.len(), 4);
        assert_eq!(panel.messages[1].content, "기존 답변");
        assert_eq!(panel.messages[2].role, ChatRole::User);
    }

    #[test]
    fn skill_progress_coalesces_stages_in_order_and_bounds_long_runs() {
        let document = analysis_document();
        let mut panel = ChatPanel::default();
        assert!(panel.begin_analysis(&document));
        for (key, message) in [
            ("connection", "로컬 모델 연결 완료"),
            ("sheet-a", "매출 시트 1/10 영역 분석"),
            ("sheet-a", "매출 시트 2/10 영역 분석"),
            ("sheet-b", "고객 시트 분석 시작"),
        ] {
            panel.update_analysis_progress(crate::skills::SkillProgress {
                key: key.into(),
                message: message.into(),
            });
        }
        assert_eq!(panel.messages.len(), 2, "tile updates must not spam chat");
        let text = &panel.messages[1].content;
        assert!(!text.contains("1/10"));
        assert!(text.contains("2/10"));
        assert!(text.find("연결 완료").unwrap() < text.find("매출 시트").unwrap());
        assert!(text.find("매출 시트").unwrap() < text.find("고객 시트").unwrap());
        for n in 0..20 {
            panel.update_analysis_progress(crate::skills::SkillProgress {
                key: format!("extra-{n}"),
                message: format!("시트 {n} 분석"),
            });
        }
        let activity = panel.analysis_activity.as_ref().unwrap();
        assert_eq!(activity.steps.len(), MAX_PROGRESS_STEPS);
        assert_eq!(activity.omitted_steps, 15);
        assert!(
            panel.messages[1]
                .content
                .contains("앞선 진행 항목 15개 생략")
        );
        let last_progress = panel.messages[1].content.clone();
        panel.finish_analysis("일부 시트를 확인하지 못했습니다.".into());
        let finished = panel.messages[1].content.clone();
        assert!(finished.contains("스킬 실행 기록"));
        assert!(finished.contains("시트 19 분석"));
        assert_ne!(last_progress, finished);
        panel.update_analysis_progress(crate::skills::SkillProgress {
            key: "late".into(),
            message: "종료 이후의 오래된 이벤트".into(),
        });
        assert_eq!(panel.messages[1].content, finished);
        assert_eq!(panel.messages.len(), 3);
    }

    #[test]
    fn history_trimming_keeps_progress_bound_to_the_current_activity() {
        let document = analysis_document();
        let mut panel = ChatPanel::default();
        panel.sync_document(Some(&document.id));
        panel.messages = (0..100)
            .map(|index| ChatMessage {
                role: ChatRole::Assistant,
                content: format!("이전 대화 {index}"),
                attachments: vec![],
            })
            .collect();
        assert!(panel.begin_analysis(&document));
        assert_eq!(panel.messages.len(), 100);
        assert_eq!(panel.analysis_activity.as_ref().unwrap().message_index, 99);
        panel.update_analysis_progress(crate::skills::SkillProgress {
            key: "current-sheet".into(),
            message: "현재 문서 시트를 분석하고 있어요.".into(),
        });
        assert_eq!(panel.messages[0].content, "이전 대화 2");
        assert_eq!(panel.messages[98].role, ChatRole::User);
        assert!(panel.messages[99].content.contains("현재 문서 시트"));
        panel.finish_analysis("분석 결과".into());
        assert_eq!(panel.messages.len(), 100);
        assert!(panel.messages[98].content.contains("현재 문서 시트"));
        assert_eq!(panel.messages[99].content, "분석 결과");
    }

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
                attachments: vec![],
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
            attachments: vec![],
        });
        panel.sync_document(Some("new"));
        assert!(tx.send(Ok("old answer".into())).is_err());
        panel.poll();
        assert!(panel.collapsed);
        assert!(panel.pending.is_none());
        assert!(panel.messages.is_empty());
    }
    #[test]
    fn followup_keeps_attachment_with_its_original_user_turn_and_respects_budget() {
        use crate::chat_attachments::AttachmentContent;
        let file = Attachment {
            name: "notes.txt".into(),
            content: AttachmentContent::Text("첨부 근거".into()),
            truncated: false,
        };
        let messages = vec![
            ChatMessage {
                role: ChatRole::User,
                content: "읽어줘".into(),
                attachments: vec![file],
            },
            ChatMessage {
                role: ChatRole::Assistant,
                content: "확인했어요".into(),
                attachments: vec![],
            },
            ChatMessage {
                role: ChatRole::User,
                content: "더 설명해줘".into(),
                attachments: vec![],
            },
        ];
        let history = recent_history(&messages);
        assert_eq!(history.len(), 3);
        assert_eq!(history[0].attachments[0].name, "notes.txt");
        assert!(history[2].attachments.is_empty());
        let mut many = Vec::new();
        for _ in 0..10 {
            many.extend(messages.clone());
        }
        let history = recent_history(&many);
        assert!(history.iter().flat_map(|m| &m.attachments).count() <= 8);
        assert!(history.windows(2).all(|m| m[0].role != m[1].role));
        assert_eq!(history.first().unwrap().role, ChatRole::User);
        assert_eq!(history.last().unwrap().content, "더 설명해줘");
    }

    #[test]
    fn document_switch_discards_pending_attachments_and_draft() {
        let mut panel = ChatPanel::default();
        panel.sync_document(Some("a"));
        let (tx, rx) = mpsc::channel();
        panel.attachment_job = Some(rx);
        panel.draft = "이전 문서 질문".into();
        panel.sync_document(Some("b"));
        assert!(tx.send(vec![]).is_err());
        assert!(panel.draft.is_empty());
        assert!(panel.attachments.is_empty());
        assert!(panel.attachment_job.is_none());
    }
    #[test]
    fn large_file_followup_shortens_prose_before_discarding_attachments() {
        use crate::chat_attachments::AttachmentContent;
        let files = (0..4)
            .map(|i| Attachment {
                name: format!("{i}.txt"),
                content: AttachmentContent::Text("x".repeat(6000)),
                truncated: false,
            })
            .collect();
        let messages = vec![
            ChatMessage {
                role: ChatRole::User,
                content: "질문".repeat(1000),
                attachments: files,
            },
            ChatMessage {
                role: ChatRole::Assistant,
                content: "응답".repeat(3000),
                attachments: vec![],
            },
            ChatMessage {
                role: ChatRole::User,
                content: "후속질문".repeat(500),
                attachments: vec![],
            },
        ];
        let history = recent_history(&messages);
        assert_eq!(history.len(), 3);
        assert_eq!(history[0].attachments.len(), 4);
        assert_eq!(history[2].content, messages[2].content);
        let bytes: usize = history
            .iter()
            .map(|m| {
                m.content.len()
                    + m.attachments
                        .iter()
                        .map(Attachment::text_len)
                        .sum::<usize>()
            })
            .sum();
        assert!(bytes <= 32000);
        assert!(history[1].content.len() < messages[1].content.len());
    }
}
