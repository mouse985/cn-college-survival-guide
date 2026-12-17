//! 随堂练习：取题 → 逐题 AI 作答 → 自动提交
//!
//! 与作业/考试同一条 AI 作答链路（主控 `ControlAgent` + 单智能体 `AnswerAgent`），
//! 区别只在题目来源和交卷协议：
//! - 题目来自随堂练习页里的 `quizList` JSON，不需要解析章节卡片；
//! - 交卷是整份 JSON 回传，不是表单字段拼装。
//!
//! 作答队列跑在 `:core`（`quiz_queue.rs`）：用户划掉主进程后仍能跑完并提交。
//! 本文件只保留主进程侧的启动/停止/轮询与只读的题目预览、状态同步。

use crate::api::quiz;
use crate::core;
use crate::entitlement;
use crate::error::{AppError, Result};
use crate::models::QuizQueueSnapshot;
use crate::state::AppState;
use crate::study_overlay;
use crate::user_auth;
use std::time::Duration;

/// 状态同步请求里的一道随堂练习
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QuizStatusQuery {
    active_id: i64,
    url: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QuizStatusView {
    active_id: i64,
    submitted: bool,
    total: usize,
    /// 单份状态读取失败的原因；不影响其它练习
    error: Option<String>,
}

/// 活动列表可能没下发 url；随堂练习的固定入口在这里补出来
fn quiz_page_url(uid: &str, class_id: i64, active_id: i64, url: &str) -> String {
    if url.trim().is_empty() {
        format!(
            "https://mobilelearn.chaoxing.com/pptTestPaper/preAddQuestion2quiz\
             ?classId={class_id}&activePrimaryId={active_id}&appType=15\
             &uid={uid}&isTeacherViewOpen=0"
        )
    } else {
        url.trim().to_string()
    }
}

/// 启动随堂练习作答队列（跑在 `:core`）
///
/// 提交不可撤销；用户停止后 worker 在题目之间收尾，不提交半份答案。
#[tauri::command]
pub(crate) async fn start_quiz_queue(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: i64,
    class_id: i64,
    active_id: i64,
    url: String,
    course_name: String,
) -> Result<QuizQueueSnapshot> {
    let session = state.session(&uid)?;
    state.ai_store.load()?;

    // 同一份练习已经在跑：直接回快照，重复点击不报错
    let core_state = core::read_state(&app)?;
    if let Some(same) = core_state.quizzes.iter().find(|q| {
        q.uid == uid
            && q.course_id == course_id
            && q.class_id == class_id
            && q.active_id == active_id
            && q.running
    }) {
        return Ok(same.clone());
    }

    user_auth::ensure_feature_access(&app, entitlement::Feature::Answer).await?;

    let url = quiz_page_url(&session.info.uid, class_id, active_id, &url);
    // 悬浮窗兼作 `:core` 的保活外壳：和刷课/作业共用同一个前台 Service
    study_overlay::start(&app)?;
    if let Err(e) = study_overlay::lock_task(&app, true) {
        study_overlay::stop(&app);
        return Err(e);
    }

    let payload = serde_json::json!({
        "uid": uid,
        "course_id": course_id,
        "class_id": class_id,
        "active_id": active_id,
        "url": url,
        "course_name": course_name,
    });
    let value = match core::send_and_wait_quiz(&app, "start_quiz", payload, Duration::from_secs(10))
        .await
    {
        Ok(value) => value,
        Err(e) => {
            study_overlay::stop(&app);
            return Err(e);
        }
    };
    serde_json::from_value(value)
        .map_err(|e| AppError::Api(format!("核心进程回执缺少随堂练习快照: {e}")))
}

/// 停止随堂练习：worker 在题目之间收尾，本轮不提交
#[tauri::command]
pub(crate) fn stop_quiz_queue(
    app: tauri::AppHandle,
    uid: String,
    course_id: i64,
    class_id: i64,
    active_id: i64,
) -> Result<Option<QuizQueueSnapshot>> {
    core::send(
        &app,
        "stop_quiz",
        serde_json::json!({
            "uid": uid,
            "course_id": course_id,
            "class_id": class_id,
            "active_id": active_id,
        }),
    )?;
    get_quiz_queue(app, uid, course_id, class_id, active_id)
}

/// 读取一份随堂练习的当前快照（没有该队列时返回 null）
#[tauri::command]
pub(crate) fn get_quiz_queue(
    app: tauri::AppHandle,
    uid: String,
    course_id: i64,
    class_id: i64,
    active_id: i64,
) -> Result<Option<QuizQueueSnapshot>> {
    Ok(core::read_state(&app)?.quizzes.into_iter().find(|q| {
        q.uid == uid
            && q.course_id == course_id
            && q.class_id == class_id
            && q.active_id == active_id
    }))
}

/// 随堂练习队列清单（PC 悬浮窗轮询用：四类队列快照里没有它，这里单独给）
#[tauri::command]
pub(crate) fn list_quiz_queues(app: tauri::AppHandle) -> Result<Vec<QuizQueueSnapshot>> {
    Ok(core::read_state(&app)?.quizzes)
}

/// 手动获取题目：只读页面并解析，不调用模型、不提交
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QuizPreview {
    total: usize,
    /// 本人已经提交过：此时页面不再下发题目
    answered: bool,
    questions: Vec<QuizPreviewQuestion>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QuizPreviewQuestion {
    index: usize,
    kind: String,
    stem: String,
    /// 选项按「A. 文本」预格式化，前端直接展示
    options: Vec<String>,
    blanks: usize,
}

#[tauri::command]
pub(crate) async fn preview_quiz(
    state: tauri::State<'_, AppState>,
    uid: String,
    class_id: i64,
    active_id: i64,
    url: String,
) -> Result<QuizPreview> {
    let session = state.session(&uid)?;
    let url = quiz_page_url(&session.info.uid, class_id, active_id, &url);
    let paper = quiz::fetch_quiz(&session.client, &url).await?;
    let questions = paper
        .questions
        .iter()
        .map(|question| QuizPreviewQuestion {
            index: question.index,
            kind: question.kind.clone(),
            stem: question.stem.clone(),
            options: question
                .options
                .iter()
                .map(|option| format!("{}. {}", option.label, option.text))
                .collect(),
            blanks: question.blanks,
        })
        .collect();
    Ok(QuizPreview {
        total: paper.raw.len(),
        answered: paper.answered,
        questions,
    })
}

/// 同步一组随堂练习的「本人是否已提交」
///
/// 逐份读页面，串行 + 350ms 间隔：这是进入页面时的一次性同步，
/// 不应该把几份练习的请求挤在同一瞬间。
#[tauri::command]
pub(crate) async fn quiz_status(
    state: tauri::State<'_, AppState>,
    uid: String,
    class_id: i64,
    items: Vec<QuizStatusQuery>,
) -> Result<Vec<QuizStatusView>> {
    let session = state.session(&uid)?;
    let mut out = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            tokio::time::sleep(Duration::from_millis(350)).await;
        }
        let url = quiz_page_url(&session.info.uid, class_id, item.active_id, &item.url);
        match quiz::fetch_quiz_status(&session.client, &url).await {
            Ok(status) => out.push(QuizStatusView {
                active_id: item.active_id,
                submitted: status.answered,
                total: status.total,
                error: None,
            }),
            Err(e) => out.push(QuizStatusView {
                active_id: item.active_id,
                submitted: false,
                total: 0,
                error: Some(e.to_string()),
            }),
        }
    }
    Ok(out)
}
