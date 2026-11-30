//! Built-in native agent skills. Skills dispatch bounded application operations;
//! model output never becomes an arbitrary command or executable code.
use crate::{
    analysis::{self, AnalysisProgress},
    domain::{Analysis, Document},
    llama::LlamaConfig,
};
use std::sync::{Arc, atomic::AtomicBool};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillId {
    AnalyzeWorkbook,
}

#[derive(Clone, Copy, Debug)]
pub struct SkillDefinition {
    pub id: SkillId,
    pub name: &'static str,
    pub description: &'static str,
    pub preset: &'static str,
}

pub const WORKBOOK_ANALYSIS: SkillDefinition = SkillDefinition {
    id: SkillId::AnalyzeWorkbook,
    name: "문서 구조 분석",
    description: "모든 시트의 표·헤더·데이터 영역과 관계를 분석해 ERD 초안을 만듭니다.",
    preset: analysis::ANALYSIS_REQUEST,
};

pub fn definition(id: SkillId) -> &'static SkillDefinition {
    match id {
        SkillId::AnalyzeWorkbook => &WORKBOOK_ANALYSIS,
    }
}

/// A stable key updates one activity row rather than appending every tile to chat.
#[derive(Clone, Debug)]
pub struct SkillProgress {
    pub key: String,
    pub message: String,
}

impl From<AnalysisProgress> for SkillProgress {
    fn from(event: AnalysisProgress) -> Self {
        let (key, message) = match event {
            AnalysisProgress::Connecting => (
                "connection".into(),
                "로컬 Llama 연결을 확인하고 있어요.".into(),
            ),
            AnalysisProgress::Connected { .. } => {
                ("connection".into(), "로컬 모델 연결을 확인했어요.".into())
            }
            AnalysisProgress::SheetStarted {
                page_id,
                page_name,
                index,
                total,
                hidden,
            } => (
                format!("sheet:{page_id}"),
                format!(
                    "{page_name}{} 시트를 살펴보고 있어요. ({index}/{total})",
                    if hidden { " (숨김)" } else { "" }
                ),
            ),
            AnalysisProgress::TileStarted {
                page_id,
                page_name,
                index,
                total,
                ..
            } => (
                format!("sheet:{page_id}"),
                format!("{page_name} · {index}/{total} 영역의 표와 헤더를 분석하고 있어요."),
            ),
            AnalysisProgress::RetryingTile {
                page_id,
                page_name,
                index,
                total,
                ..
            } => (
                format!("sheet:{page_id}"),
                format!("{page_name} · {index}/{total} 영역의 구조를 다시 확인하고 있어요."),
            ),
            AnalysisProgress::Reconciling {
                page_id, page_name, ..
            } => (
                format!("sheet:{page_id}"),
                format!("{page_name} · 영역 사이의 표 경계와 헤더 관계를 정리하고 있어요."),
            ),
            AnalysisProgress::SheetFinished {
                page_id,
                page_name,
                state,
                tables,
                tiles_completed,
                tiles_total,
            } => {
                let detail = match state.as_str() {
                    "complete" => format!("테이블 {tables}개를 확인했어요."),
                    "empty" => "분석할 셀 데이터가 없는 시트예요.".into(),
                    "unsupported" => "현재 형식은 구조 분석을 지원하지 않아요.".into(),
                    "partial" => format!(
                        "테이블 {tables}개를 찾았지만 일부 영역은 추가 검토가 필요해요. ({tiles_completed}/{tiles_total} 영역 처리)"
                    ),
                    _ => format!(
                        "분석을 완료하지 못했어요. ({tiles_completed}/{tiles_total} 영역 처리)"
                    ),
                };
                (
                    format!("sheet:{page_id}"),
                    format!("{page_name} · {detail}"),
                )
            }
            AnalysisProgress::BuildingHeaders => (
                "headers".into(),
                "병합된 헤더의 단계와 부모·자식 관계를 정리하고 있어요.".into(),
            ),
            AnalysisProgress::HeadersReady => (
                "headers".into(),
                "확인한 표의 헤더 계층을 정리했어요.".into(),
            ),
            AnalysisProgress::GeneratingSchema => (
                "schema".into(),
                "확인한 표에서 값의 타입과 키·관계 후보를 정리하고 ERD 초안을 만들고 있어요."
                    .into(),
            ),
            AnalysisProgress::SchemaReady {
                entities,
                relationships,
            } => (
                "schema".into(),
                if entities == 0 {
                    "구조 정리를 마쳤지만 ERD를 만들 엔터티를 찾지 못했어요.".into()
                } else {
                    format!(
                        "엔터티 {entities}개와 관계 후보 {relationships}개로 ERD 초안을 만들었어요."
                    )
                },
            ),
        };
        Self { key, message }
    }
}

/// Execute a registered skill against the current document, on the caller's worker.
pub fn execute(
    id: SkillId,
    document: Document,
    config: LlamaConfig,
    progress: impl Fn(SkillProgress) + Send,
    cancel: Arc<AtomicBool>,
) -> anyhow::Result<Analysis> {
    match id {
        SkillId::AnalyzeWorkbook => analysis::analyze_with_progress(
            document,
            config,
            move |event| progress(event.into()),
            cancel,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn partial_and_unsupported_sheets_keep_source_identity_and_do_not_claim_success() {
        let started = SkillProgress::from(AnalysisProgress::SheetStarted {
            page_id: "sheet-1".into(),
            page_name: "Summary".into(),
            index: 1,
            total: 2,
            hidden: true,
        });
        let partial = SkillProgress::from(AnalysisProgress::SheetFinished {
            page_id: "sheet-1".into(),
            page_name: "Summary".into(),
            state: "partial".into(),
            tables: 2,
            tiles_completed: 3,
            tiles_total: 4,
        });
        let unsupported = SkillProgress::from(AnalysisProgress::SheetFinished {
            page_id: "sheet-2".into(),
            page_name: "Summary".into(),
            state: "unsupported".into(),
            tables: 0,
            tiles_completed: 0,
            tiles_total: 0,
        });
        assert_eq!(
            started.key, partial.key,
            "one sheet must update the same activity"
        );
        assert_ne!(
            partial.key, unsupported.key,
            "identical names must not merge source pages"
        );
        assert!(started.message.contains("숨김"));
        assert!(partial.message.contains("추가 검토"));
        assert!(partial.message.contains("3/4"));
        assert!(unsupported.message.contains("지원하지"));
    }

    #[test]
    fn cancelled_skill_dispatch_stops_before_model_connection_or_progress() {
        let document = Document {
            id: "cancelled".into(),
            name: "cancelled.xlsx".into(),
            format: "xlsx".into(),
            pages: vec![],
            warnings: vec![],
        };
        let calls = AtomicUsize::new(0);
        let result = execute(
            SkillId::AnalyzeWorkbook,
            document,
            LlamaConfig {
                base_url: "invalid://must-not-connect".into(),
                ..Default::default()
            },
            |_| {
                calls.fetch_add(1, Ordering::Relaxed);
            },
            Arc::new(AtomicBool::new(true)),
        );
        assert!(result.unwrap_err().to_string().contains("cancelled"));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }
}
