//! 主上下文：默认一个主上下文，内容由用户自己管。
//! - 智能体自动写入：面试官的话（partial/chat/question）、面试者的回答；
//! - 用户手动操作：查看、清空、删单条、追加备注（note）。
//! 发给面试者模型的历史就是这里的条目按序拼成的文本。

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

/// 条目角色：面试官 / 面试者（回答）/ 用户备注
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

pub static CONTEXT: LazyLock<parking_lot_compat::Mutex<Vec<ContextEntry>>> =
    LazyLock::new(|| parking_lot_compat::Mutex::new(Vec::new()));

/// 上下文条目上限：超过就丢最旧的（对话很长时防止无限增长）
const CONTEXT_MAX: usize = 200;

/// 一个极薄的 std Mutex 包装，避免在本模块直接散布锁错误处理
mod parking_lot_compat {
    pub struct Mutex<T>(std::sync::Mutex<T>);

    impl<T> Mutex<T> {
        pub fn new(v: T) -> Self {
            Self(std::sync::Mutex::new(v))
        }

        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
            self.0.lock().unwrap_or_else(|e| e.into_inner())
        }
    }
}

fn now_stamp() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

/// 追加一条上下文（id 与时间戳在这里统一生成）
pub fn push_new(role: Role, kind: &str, text: String) {
    let mut list = CONTEXT.lock();
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let entry = ContextEntry {
        id,
        role,
        kind: kind.to_string(),
        at: now_stamp(),
        text,
    };
    list.push(entry);
    while list.len() > CONTEXT_MAX {
        list.remove(0);
    }
}

/// 用户的备注条目
pub fn push_note(text: String) {
    push_new(Role::Note, "note", text);
}

#[tauri::command]
pub fn ia_context_view() -> Result<Vec<ContextEntry>> {
    Ok(CONTEXT.lock().clone())
}

#[tauri::command]
pub fn ia_context_clear() -> Result<()> {
    CONTEXT.lock().clear();
    Ok(())
}

#[tauri::command]
pub fn ia_context_remove(id: u64) -> Result<()> {
    let mut list = CONTEXT.lock();
    let before = list.len();
    list.retain(|e| e.id != id);
    if list.len() == before {
        return Err(AppError::Platform(format!("找不到上下文条目 #{id}")));
    }
    Ok(())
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

/// 拼给面试者模型的历史文本
/// 注入模型的对话情景。
///
/// 只取最近 8 轮问答：面试进行到后期，全量历史会把 prompt 撑到几千字，
/// prefill 成本是线性增长的，而真正有用的通常只是最近几轮。
/// 手动备注（`Role::Note`）是用户主动提供、希望一直生效的背景，全部保留。
pub fn transcript_for_model() -> String {
    /// 最近多少轮问答进 prompt
    const RECENT_EXCHANGES: usize = 8;

    let list = CONTEXT.lock();

    // 先找出所有「题」的下标，用倒数第 8 个作为注入起点
    let question_idx: Vec<usize> = list
        .iter()
        .enumerate()
        .filter(|(_, e)| e.kind == "question")
        .map(|(i, _)| i)
        .collect();
    let start = if question_idx.len() > RECENT_EXCHANGES {
        question_idx[question_idx.len() - RECENT_EXCHANGES]
    } else {
        0
    };

    list.iter()
        .enumerate()
        // 起点之后全要；起点之前只保留备注
        .filter(|(i, e)| *i >= start || matches!(e.role, Role::Note))
        .map(|(_, e)| {
            let who = match e.role {
                Role::Interviewer => "面试官",
                Role::Candidate => "我",
                Role::Note => "备注",
            };
            format!("[{who} {}] {}", e.at, e.text)
        })
        .collect::<Vec<_>>()
        .join("\n")
}
