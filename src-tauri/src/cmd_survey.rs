use crate::api::survey;
use crate::core;
use crate::error::{AppError, Result};
use crate::models::SurveyQueueSnapshot;
use crate::state::AppState;
use crate::study_overlay;
use std::time::Duration;

/// 问卷提交状态判定的间隔：每次都要拉整张页面，比答题请求更重
const BETWEEN_STATUS: Duration = Duration::from_millis(400);

/// 单份问卷的云端状态
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SurveyStatus {
    pub url: String,
    /// 页面直接给「已提交」终态
    pub answered: bool,
    pub ended: bool,
    /// 单份判定失败的原因。限流会整轮中止，不会走到这里
    pub error: Option<String>,
}

/// 逐份判定问卷的提交状态
///
/// 服务端的活动列表不返回「本人已答」，只能靠问卷页的「已提交」提示条判断，
/// 因此每份问卷都要发一次请求。两种错误必须区别对待：
/// - 限流/封禁是账号级状态，继续发只会加深风控，整轮立即中止；
/// - 单份页面解析失败只影响那一份，记录原因后继续，不能连坐其它问卷。
#[tauri::command]
pub(crate) async fn survey_status(
    state: tauri::State<'_, AppState>,
    uid: String,
    urls: Vec<String>,
) -> Result<Vec<SurveyStatus>> {
    let session = state.session(&uid)?;
    let mut out = Vec::with_capacity(urls.len());
    for (index, url) in urls.iter().enumerate() {
        if index > 0 {
            tokio::time::sleep(BETWEEN_STATUS).await;
        }
        match survey::fetch_paper(&session.client, url).await {
            Ok(paper) => out.push(SurveyStatus {
                url: url.clone(),
                answered: paper.answered,
                ended: paper.ended,
                error: None,
            }),
            Err(e @ AppError::RateLimited { .. }) => return Err(e),
            Err(e) => out.push(SurveyStatus {
                url: url.clone(),
                answered: false,
                ended: false,
                error: Some(e.to_string()),
            }),
        }
    }
    Ok(out)
}

/// 启动问卷作答队列（跑在 `:core`：划掉主进程也能跑完并提交）
///
/// 提交不可撤销：任何一题失败都会中止，绝不交半份问卷。
#[tauri::command]
pub(crate) async fn start_survey_queue(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    uid: String,
    url: String,
    course_name: String,
) -> Result<SurveyQueueSnapshot> {
    state.ai_store.load()?;

    // 同一份问卷已经在跑：直接回快照，重复点击不报错
    let core_state = core::read_state(&app)?;
    if let Some(same) = core_state
        .surveys
        .iter()
        .find(|q| q.uid == uid && q.url == url && q.running)
    {
        return Ok(same.clone());
    }

    // 悬浮窗兼作 `:core` 的保活外壳：和刷课/作业共用同一个前台 Service
    study_overlay::start(&app)?;
    if let Err(e) = study_overlay::lock_task(&app, true) {
        study_overlay::stop(&app);
        return Err(e);
    }

    let payload = serde_json::json!({
        "uid": uid,
        "url": url,
        "course_name": course_name,
    });
    let value =
        match core::send_and_wait_survey(&app, "start_survey", payload, Duration::from_secs(10))
            .await
        {
            Ok(value) => value,
            Err(e) => {
                study_overlay::stop(&app);
                return Err(e);
            }
        };
    serde_json::from_value(value)
        .map_err(|e| AppError::Api(format!("核心进程回执缺少问卷快照: {e}")))
}

/// 停止问卷作答：worker 在题目之间收尾，本轮不提交
#[tauri::command]
pub(crate) fn stop_survey_queue(
    app: tauri::AppHandle,
    uid: String,
    url: String,
) -> Result<Option<SurveyQueueSnapshot>> {
    core::send(
        &app,
        "stop_survey",
        serde_json::json!({ "uid": uid, "url": url }),
    )?;
    get_survey_queue(app, uid, url)
}

/// 读取一份问卷的当前快照（没有该队列时返回 null）
#[tauri::command]
pub(crate) fn get_survey_queue(
    app: tauri::AppHandle,
    uid: String,
    url: String,
) -> Result<Option<SurveyQueueSnapshot>> {
    Ok(core::read_state(&app)?
        .surveys
        .into_iter()
        .find(|q| q.uid == uid && q.url == url))
}

/// 问卷队列清单（PC 悬浮窗轮询用：四类队列快照里没有它，这里单独给）
#[tauri::command]
pub(crate) fn list_survey_queues(app: tauri::AppHandle) -> Result<Vec<SurveyQueueSnapshot>> {
    Ok(core::read_state(&app)?.surveys)
}
