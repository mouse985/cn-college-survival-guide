//! 悬浮窗展示数据

/// 桌面端软件内悬浮窗读取智能体动作与流式正文。
///
/// Android 的 `StudyOverlayService` 读 `agent_activity.json`；桌面端与队列同进程，
/// 直接读内存快照，不再为一份 UI 数据写文件。
#[tauri::command]
pub(crate) fn get_overlay_activity() -> serde_json::Value {
    crate::study_overlay::activity_snapshot()
}

/// 网页答题任务的在跑状态（PC 悬浮窗据此画「网页答题」卡）
///
/// 网页答题不是队列，四类队列快照里没有它；这里单独给出一张卡需要的事实。
/// 没有任务在跑时返回 None，前端就不画这张卡。
#[tauri::command]
pub(crate) fn get_web_answer_task() -> Option<serde_json::Value> {
    crate::study_overlay::web_task_title().map(|title| {
        serde_json::json!({ "title": title, "running": true })
    })
}

/// 停止网页答题：落取消标志，填答循环在两题之间看到就退出
///
/// 正在写回的那一题会完整走完（半途断手只会把页面写坏），这是刻意的不即时。
#[tauri::command]
pub(crate) fn stop_web_answer() -> bool {
    crate::study_overlay::web_task_cancel();
    true
}
