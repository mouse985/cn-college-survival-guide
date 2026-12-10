//! 悬浮窗展示数据

/// 桌面端软件内悬浮窗读取智能体动作与流式正文。
///
/// Android 的 `StudyOverlayService` 读 `agent_activity.json`；桌面端与队列同进程，
/// 直接读内存快照，不再为一份 UI 数据写文件。
#[tauri::command]
pub(crate) fn get_overlay_activity() -> serde_json::Value {
    crate::study_overlay::activity_snapshot()
}
