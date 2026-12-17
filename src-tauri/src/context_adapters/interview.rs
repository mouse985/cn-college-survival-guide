//! 面试主上下文适配层：保留 ia_context_* 同名命令与前端返回结构，
//! 内部统一接入 context 内核（MemoryJournal + interview profile）。

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use crate::context::engine::ContextHandle;
use crate::context::entry::{EntryDraft, EntryKind, Tag};
use crate::context::journal::MemoryJournal;
use crate::context::policy::{
    CompressionProfile, ContextProfile, KeepRule, PinRule, RenderRule, StorageRule,
};
use crate::error::{AppError, Result};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Role {
    Interviewer,
    Candidate,
    Note,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ContextEntry {
    pub id: u64,
    pub role: Role,
    /// partial | chat | question | answer | note
    pub kind: String,
    /// 本地时间 HH:MM:SS
    pub at: String,
    pub text: String,
}

const CONTEXT_MAX: usize = 200;

fn now_stamp() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

fn interview_profile() -> ContextProfile {
    let mut profile = ContextProfile::research_standard();
    profile.name = "interview";
    profile.budget.max_tokens = 16_000;
    profile.pin = vec![PinRule::Tag(Tag::new("note"))];
    profile.keep = vec![KeepRule::LastTurns { count: 8 }];
    profile.storage = StorageRule::Memory;
    profile.render = RenderRule {
        include_citation_tags: false,
        tool_result_first_line: false,
        render_refs: false,
    };
    profile.compression = CompressionProfile::disabled();
    profile
}

struct InterviewContext {
    records: Vec<ContextEntry>,
    next_id: u64,
    handle: ContextHandle,
}

impl InterviewContext {
    fn new() -> Self {
        let handle = ContextHandle::new(interview_profile(), Box::new(MemoryJournal::new()))
            .expect("面试上下文内核初始化不应失败");
        Self {
            records: Vec::new(),
            next_id: 1,
            handle,
        }
    }

    fn entry_draft(record: &ContextEntry) -> EntryDraft {
        let (kind, tag) = match record.role {
            Role::Interviewer => (EntryKind::User, "interviewer"),
            Role::Candidate => (EntryKind::Assistant, "candidate"),
            Role::Note => (EntryKind::Note, "note"),
        };
        EntryDraft::text(kind, record.text.clone())
            .with_tag(tag)
            .with_tag(record.kind.clone())
            .with_tag(format!("at:{}", record.at))
    }

    fn rebuild_handle(&mut self) {
        let mut handle = ContextHandle::new(interview_profile(), Box::new(MemoryJournal::new()))
            .expect("面试上下文内核重建不应失败");
        for record in &self.records {
            let _ = handle.append(Self::entry_draft(record));
        }
        self.handle = handle;
    }

    fn push(&mut self, role: Role, kind: &str, text: String) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.records.push(ContextEntry {
            id,
            role,
            kind: kind.to_string(),
            at: now_stamp(),
            text,
        });
        while self.records.len() > CONTEXT_MAX {
            self.records.remove(0);
            self.rebuild_handle();
            return id;
        }
        let record = self.records.last().expect("刚写入的记录必然存在").clone();
        if self.handle.append(Self::entry_draft(&record)).is_err() {
            self.rebuild_handle();
        }
        id
    }
}

static CONTEXT: LazyLock<std::sync::Mutex<InterviewContext>> =
    LazyLock::new(|| std::sync::Mutex::new(InterviewContext::new()));

fn with_context<T>(f: impl FnOnce(&mut InterviewContext) -> T) -> T {
    let mut guard = CONTEXT.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// 追加一条上下文（id 与时间戳在这里统一生成）
pub fn push_new(role: Role, kind: &str, text: String) {
    with_context(|ctx| {
        ctx.push(role, kind, text);
    });
}

/// 用户的备注条目
pub fn push_note(text: String) {
    push_new(Role::Note, "note", text);
}

#[tauri::command]
pub fn ia_context_view() -> Result<Vec<ContextEntry>> {
    Ok(with_context(|ctx| ctx.records.clone()))
}

#[tauri::command]
pub fn ia_context_clear() -> Result<()> {
    with_context(|ctx| {
        ctx.records.clear();
        ctx.rebuild_handle();
    });
    Ok(())
}

#[tauri::command]
pub fn ia_context_remove(id: u64) -> Result<()> {
    with_context(|ctx| {
        let before = ctx.records.len();
        ctx.records.retain(|entry| entry.id != id);
        if ctx.records.len() == before {
            return Err(AppError::Platform(format!("找不到上下文条目 #{id}")));
        }
        ctx.rebuild_handle();
        Ok(())
    })
}

#[tauri::command]
pub fn ia_context_note(text: String) -> Result<()> {
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err(AppError::Platform("备注内容不能为空".into()));
    }
    push_note(text);
    Ok(())
}

fn format_transcript(records: &[ContextEntry]) -> String {
    const RECENT_EXCHANGES: usize = 8;
    let question_idx: Vec<usize> = records
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.kind == "question")
        .map(|(index, _)| index)
        .collect();
    let start = if question_idx.len() > RECENT_EXCHANGES {
        question_idx[question_idx.len() - RECENT_EXCHANGES]
    } else {
        0
    };
    records
        .iter()
        .enumerate()
        .filter(|(index, entry)| *index >= start || matches!(entry.role, Role::Note))
        .map(|(_, entry)| {
            let who = match entry.role {
                Role::Interviewer => "面试官",
                Role::Candidate => "我",
                Role::Note => "备注",
            };
            format!("[{who} {}] {}", entry.at, entry.text)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 拼给面试者模型的历史文本：最近 8 轮问答 + 全部手动备注。
pub fn transcript_for_model() -> String {
    with_context(|ctx| format_transcript(&ctx.records))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_keeps_recent_questions_and_notes() {
        let mut records = Vec::new();
        let mut id = 1u64;
        let mut push = |records: &mut Vec<ContextEntry>, role: Role, kind: &str, text: &str| {
            records.push(ContextEntry {
                id,
                role,
                kind: kind.to_string(),
                at: "12:00:00".to_string(),
                text: text.to_string(),
            });
            id += 1;
        };
        push(&mut records, Role::Note, "note", "备注背景");
        for index in 0..10 {
            push(
                &mut records,
                Role::Interviewer,
                "question",
                &format!("问题{index}"),
            );
            push(
                &mut records,
                Role::Candidate,
                "answer",
                &format!("回答{index}"),
            );
        }
        let transcript = format_transcript(&records);
        assert!(transcript.contains("备注背景"));
        assert!(transcript.contains("问题2"));
        assert!(!transcript.contains("问题1"));
    }
}
