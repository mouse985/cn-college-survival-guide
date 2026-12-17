//! study-overlay：刷课期间把进程挂成前台服务，并用系统级悬浮窗显示进度。
//!
//! ## 进程边界（路线 B）
//!
//! Tauri 的 Android 实现是 activity 驱动的：`WryActivity.onDestroy()` 会调用
//! `Rust.onDestroy(this)`，而「从最近任务列表划掉应用」走的是
//! `removeTask(killProcess=true)`，它是**进程级**的——`am_proc_died` 直接把整个主进程
//! 干掉，不给 `onDestroy` 任何机会。所以只要刷课 worker 还活在主进程里，就必然被一起杀。
//!
//! 因此刷课被拆到 `android:process=":core"` 的独立进程：
//!
//! - 主进程：Tauri Activity + WebView + UI 命令（账号、签到、位置、任务点扫描）；
//! - `:core`：`StudyOverlayService`（前台 `specialUse`）+ `StudyAlarmReceiver`
//!   + 由 JNI 拉起的第二份 Rust runtime（刷课队列 worker + 悬浮窗状态发布）。
//!
//! 主进程被划掉后 `:core` 仍然存活，刷课与悬浮窗不受影响。
//!
//! ## 为什么跨进程通道是文件
//!
//! 两个进程之间没有 Tauri 的 `run_on_main_thread` / `run_mobile_plugin` 可用——
//! 那条链是绕着「当前 Activity」走的，主进程一没就断。所以约定落在应用私有目录：
//!
//! - `study_core_inbox/`：主进程 → `:core` 的命令（一个文件一条，按文件名排序消费）；
//! - `study_core_state.json`：`:core` → 主进程的全部队列快照（供 UI 轮询）；
//! - `study_overlay_state.json`：`:core` → Service 的悬浮窗帧（`seq` 单调递增），
//!   Service 每秒读一次并按秒插值；
//! - `study_overlay_stop`：悬浮窗「停止」按钮落下的标志文件，`:core` 每轮读后删除。
//!
//! 本模块只负责「主进程这一侧」的插件调用（权限查询、拉起服务、最近任务可见性）
//! 以及两侧共用的文件读写工具。真正的状态发布循环在 `core.rs` 里，跑在 `:core` 进程。

use crate::error::{AppError, Result};
use tauri::{
    Manager, Wry,
    plugin::{Builder, TauriPlugin},
};

/// `:core` → Service 的悬浮窗状态文件：`{"seq":N,"state":"running"|"finished",...}`
pub(crate) const STATE_FILE: &str = "study_overlay_state.json";

/// Service → `:core` 的停止标志文件，文件存在即表示用户点了悬浮窗上的「停止」
///
/// 只有安卓有第二个进程，桌面端的 core 与主进程同进程，停止走的是内存标志，
/// 不会用到这个文件。
#[cfg(target_os = "android")]
pub(crate) const STOP_FILE: &str = "study_overlay_stop";

/// Service → `:core` 的「提交」标志文件
///
/// 有跳过题时队列不自动交卷，停在等提交；用户点悬浮窗上的「提交」才落下这个文件。
#[cfg(target_os = "android")]
pub(crate) const SUBMIT_FILE: &str = "study_overlay_submit";

/// 状态目录（Kotlin 侧的 `filesDir`），由 `:core` 启动时通过 JNI 传入
///
/// 同进程共享一个私有目录，所以不需要把路径写死在 Rust 里：
/// 由 Android 自己给出绝对路径，Rust 侧只负责往里写。
///
/// 注意它只在 `:core` 进程里被赋值：主进程既不需要也写不到这个文件。
#[cfg(target_os = "android")]
static OVERLAY_DIR: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

/// 插件通道的等待上限
///
/// Activity 被销毁后这条通道可能没有人回话，收尾流程不能无限期卡在这里等一个永远不来的结果。
const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

#[cfg(target_os = "android")]
pub struct StudyOverlay(tauri::plugin::PluginHandle<Wry>);

#[cfg(target_os = "android")]
impl StudyOverlay {
    fn status(&self) -> Result<bool> {
        let value = self
            .0
            .run_mobile_plugin::<serde_json::Value>("status", serde_json::json!({}))
            .map_err(|e| AppError::Overlay(format!("读取悬浮窗权限失败: {e}")))?;
        Ok(value
            .get("granted")
            .and_then(|v| v.as_bool())
            .unwrap_or(false))
    }

    fn request_permission(&self) -> Result<()> {
        self.0
            .run_mobile_plugin::<serde_json::Value>("requestPermission", serde_json::json!({}))
            .map(|_| ())
            .map_err(|e| AppError::Overlay(format!("打开悬浮窗授权页失败: {e}")))
    }

    /// 启动 `:core` 进程里的前台服务
    fn start(&self) -> Result<()> {
        self.0
            .run_mobile_plugin::<serde_json::Value>("start", serde_json::json!({}))
            .map(|_| ())
            .map_err(|e| AppError::Overlay(format!("启动悬浮窗服务失败: {e}")))
    }

    fn lock_task(&self, exclude: bool) -> Result<()> {
        self.0
            .run_mobile_plugin::<serde_json::Value>(
                "lockTask",
                serde_json::json!({ "exclude": exclude }),
            )
            .map(|_| ())
            .map_err(|e| AppError::Overlay(format!("设置最近任务可见性失败: {e}")))
    }

    fn files_dir(&self) -> Result<String> {
        let value = self
            .0
            .run_mobile_plugin::<serde_json::Value>("filesDir", serde_json::json!({}))
            .map_err(|e| AppError::Overlay(format!("读取应用私有目录失败: {e}")))?;
        value
            .get("dir")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| AppError::Overlay("插件没有回传应用私有目录".into()))
    }
}

#[cfg(not(target_os = "android"))]
pub struct StudyOverlay;

#[cfg(not(target_os = "android"))]
impl StudyOverlay {
    fn status(&self) -> Result<bool> {
        Ok(false)
    }

    fn request_permission(&self) -> Result<()> {
        Ok(())
    }

    fn start(&self) -> Result<()> {
        Ok(())
    }

    fn lock_task(&self, _exclude: bool) -> Result<()> {
        Ok(())
    }
}

/// 初始化插件：只注册 Kotlin 宿主类，无其它状态
pub fn init() -> TauriPlugin<Wry> {
    Builder::new("study-overlay")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            {
                let handle = api
                    .register_android_plugin("com.qingqian.app", "StudyOverlayPlugin")
                    .map_err(|e| e.to_string())?;
                app.manage(StudyOverlay(handle));
            }
            #[cfg(not(target_os = "android"))]
            {
                let _ = api;
                app.manage(StudyOverlay);
            }
            Ok(())
        })
        .build()
}

/// 插件调用必须回主线程，这里同步等结果
///
/// 带超时：Activity 已销毁时没人回话，直接报错比永久挂起更接近事实。
fn call<R: Send + 'static>(
    app: &tauri::AppHandle,
    f: impl FnOnce(&StudyOverlay) -> Result<R> + Send + 'static,
) -> Result<R> {
    let handle = app.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let result = match handle.try_state::<StudyOverlay>() {
            Some(plugin) => f(&plugin),
            None => Err(AppError::Overlay("悬浮窗插件尚未注册".into())),
        };
        let _ = tx.send(result);
    })
    .map_err(|e| AppError::Overlay(format!("悬浮窗调用失败: {e}")))?;
    rx.recv_timeout(CALL_TIMEOUT)
        .map_err(|e| AppError::Overlay(format!("悬浮窗结果读取失败: {e}")))?
}

/// 记录状态目录（只由 `:core` 的 JNI 入口调用）
#[cfg(target_os = "android")]
pub(crate) fn set_overlay_dir(dir: &std::path::Path) {
    *OVERLAY_DIR.lock().unwrap() = Some(dir.to_path_buf());
}

#[cfg(target_os = "android")]
pub(crate) fn overlay_dir() -> Option<std::path::PathBuf> {
    OVERLAY_DIR.lock().unwrap().clone()
}

/// `:core` → Service 的智能体动作流（悬浮窗大卡片实时展示）
#[cfg(target_os = "android")]
pub(crate) const ACTIVITY_FILE: &str = "agent_activity.json";

/// 动作流只保留最近几条：悬浮窗一共就那么大，旧动作没有展示价值
const ACTIVITY_KEEP: usize = 8;

/// 对话流最多保留多少块：思考/正文/工具签/参数/回执都算一块，
/// 一题完整链路动辄十几块，留 60 块才能翻得到前面写了什么
const BLOCK_KEEP: usize = 60;

/// 每个正文块最多保留的尾部字数：主观题答案可能上千字，
/// 悬浮窗翻阅以「最近几段」为主，再老的内容留给 trajectory.jsonl
const BLOCK_TEXT_MAX: usize = 800;

/// 动作 + 对话流的进程内快照
///
/// `lines` 是顶部动作签（最近几条）；`blocks` 是对话流——正文段落、
/// 工具签、提示按时间顺序往下长，历史全部保留、可向上翻阅。
/// Android 写文件给 Service 读；桌面端同进程，前端直接读这份内存。
#[derive(Default)]
struct OverlayActivity {
    lines: Vec<serde_json::Value>,
    blocks: Vec<serde_json::Value>,
}

static ACTIVITY: std::sync::Mutex<OverlayActivity> = std::sync::Mutex::new(OverlayActivity {
    lines: Vec::new(),
    blocks: Vec::new(),
});

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn snapshot(state: &OverlayActivity) -> serde_json::Value {
    serde_json::json!({ "lines": state.lines, "blocks": state.blocks })
}

/// 发布一条智能体动作，供悬浮窗实时展示。
///
/// 与队列状态分开：状态每秒刷新一次，动作是零星事件；
/// 混在一个文件里会让「每秒覆盖」把动作冲掉。
pub(crate) fn activity(kind: &str, text: &str) {
    let now = now_millis();
    let payload = {
        let mut state = ACTIVITY.lock().unwrap();
        state
            .lines
            .push(serde_json::json!({ "kind": kind, "text": text, "at": now }));
        if state.lines.len() > ACTIVITY_KEEP {
            let drop = state.lines.len() - ACTIVITY_KEEP;
            state.lines.drain(0..drop);
        }
        snapshot(&state)
    };
    write_activity_file(&payload);
}

/// 清空动作流（新题目开始时调用，避免上题的记录留在悬浮窗里）
pub(crate) fn clear_activity() {
    let mut state = ACTIVITY.lock().unwrap();
    state.lines.clear();
    state.blocks.clear();
    drop(state);
    #[cfg(target_os = "android")]
    if let Some(dir) = overlay_dir() {
        let _ = std::fs::remove_file(dir.join(ACTIVITY_FILE));
    }
}

/// 只清对话流，保留顶部动作签
pub(crate) fn clear_activity_blocks() {
    let payload = {
        let mut state = ACTIVITY.lock().unwrap();
        state.blocks.clear();
        snapshot(&state)
    };
    write_activity_file(&payload);
}

// ---------------------------------------------------------------------------
// 网页答题任务（内置浏览器页内 AI 作答）
//
// 它不是队列：没有 worker、没有心跳，就是一次按钮触发的整卷填答。
// 但悬浮窗的强链接（窗口存在 ⇔ 任务在跑）需要知道「有任务在跑」，
// 所以这里登记一个进程内的在跑标记：开始作答时落、收尾时清，
// `desktop_tray::has_running_tasks` 读它来决定是否建窗/收窗。
// ---------------------------------------------------------------------------

/// 在跑的网页答题任务（Some 即在跑，值是展示用的标题）
static WEB_TASK: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// 网页答题的取消标志：悬浮窗「停止」落下，填答循环在两题之间检查
static WEB_TASK_CANCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 网页答题开始：登记在跑标记并清空活动流（上一轮的段落不再留）
pub(crate) fn web_task_begin(title: &str) {
    *WEB_TASK.lock().unwrap() = Some(title.to_string());
    WEB_TASK_CANCEL.store(false, std::sync::atomic::Ordering::Relaxed);
    clear_activity();
    activity("ok", &format!("{title} 开始"));
}

/// 页面识别完成后补上真实标题（开始时只有入口标签，还没有页面标题）
pub(crate) fn web_task_rename(title: &str) {
    if let Some(slot) = WEB_TASK.lock().unwrap().as_mut() {
        *slot = title.to_string();
    }
}

/// 网页答题收尾：清掉在跑标记（悬浮窗对账线程随即撤窗）
pub(crate) fn web_task_end() {
    *WEB_TASK.lock().unwrap() = None;
    WEB_TASK_CANCEL.store(false, std::sync::atomic::Ordering::Relaxed);
}

/// 是否有网页答题在跑（`has_running_tasks` 的判定项之一）
pub(crate) fn web_task_running() -> bool {
    WEB_TASK.lock().unwrap().is_some()
}

/// 在跑任务的标题（悬浮窗卡片用）
pub(crate) fn web_task_title() -> Option<String> {
    WEB_TASK.lock().unwrap().clone()
}

/// 用户点了悬浮窗上的「停止」：填答循环在两题之间看到就退出
pub(crate) fn web_task_cancel() {
    WEB_TASK_CANCEL.store(true, std::sync::atomic::Ordering::Relaxed);
    activity("warn", "已请求停止，本题结束后退出");
}

/// 停止标志是否已落下
pub(crate) fn web_task_cancelled() -> bool {
    WEB_TASK_CANCEL.load(std::sync::atomic::Ordering::Relaxed)
}

/// 流式落盘节流：模型每个 token 都写一次文件纯属浪费，悬浮窗也是每秒才读一次
#[cfg(target_os = "android")]
const STREAM_WRITE_MS: u64 = 200;

#[cfg(target_os = "android")]
static STREAM_LAST_WRITE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 流式分片的一段：`kind` 为 `model`（正文）或 `think`（思考）
///
/// 内存每次都更新；Android 落盘按 `STREAM_WRITE_MS` 节流。
/// 顶部动作行与对话流块都按 kind 续写：思考与正文各自成段，互不混排；
/// 换段时轮数 +1，让「第 N 轮 · 流式输出」与对话流同步推进。
pub(crate) fn activity_stream(kind: &str, delta: &str) {
    activity_stream_src("agent", kind, delta);
}

/// 带「来源」的流式分片：`src` 为 `agent`（做题智能体）或 `ctrl`（主控判断点：
/// 审题、指挥官、整卷抽取）。来源写进对话流块，前端按它打「控」印，
/// 用户能分清哪段字是谁说的。
pub(crate) fn activity_stream_src(src: &str, kind: &str, delta: &str) {
    // 对话流里的块类型：思考块独立成段，样式也不同
    let block_kind = if kind == "think" { "think" } else { "text" };
    let payload = {
        let mut state = ACTIVITY.lock().unwrap();
        // 流式分片只进对话流，不写顶部动作签：
        // 签是「离散事件」（工具调用/失败/警告）的位置，塞进半句话只会变成噪声
        let appending = matches!(
            state.blocks.last(),
            Some(block)
                if block.get("stream").and_then(serde_json::Value::as_bool) == Some(true)
                    && block.get("kind").and_then(serde_json::Value::as_str) == Some(block_kind)
                    && block.get("src").and_then(serde_json::Value::as_str).unwrap_or("agent") == src
        );
        if appending {
            if let Some(block) = state.blocks.last_mut() {
                let mut text = block
                    .get("text")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                text.push_str(delta);
                block["text"] = serde_json::json!(tail_chars(&text, BLOCK_TEXT_MAX));
            }
        } else {
            state.blocks.push(serde_json::json!({
                "kind": block_kind,
                "text": tail_chars(delta, BLOCK_TEXT_MAX),
                "stream": true,
                "src": src,
            }));
            trim_blocks(&mut state.blocks);
        }
        snapshot(&state)
    };
    #[cfg(target_os = "android")]
    {
        let now = now_millis();
        let last_write = STREAM_LAST_WRITE_MS.load(std::sync::atomic::Ordering::Relaxed);
        if now.saturating_sub(last_write) < STREAM_WRITE_MS {
            return;
        }
        STREAM_LAST_WRITE_MS.store(now, std::sync::atomic::Ordering::Relaxed);
    }
    write_activity_file(&payload);
}

/// 一轮模型输出结束：把流式行与正文块定稿；这一轮没有正文（只调工具）时不另起块
pub(crate) fn activity_stream_end(kind: &str, fallback: &str) {
    let now = now_millis();
    let payload = {
        let mut state = ACTIVITY.lock().unwrap();
        let ended = match state.lines.last_mut() {
            Some(last)
                if last.get("stream").and_then(serde_json::Value::as_bool) == Some(true)
                    && last.get("kind").and_then(serde_json::Value::as_str) == Some(kind) =>
            {
                last["stream"] = serde_json::json!(false);
                last["at"] = serde_json::json!(now);
                true
            }
            _ => false,
        };
        // 只关掉同类型的那一块：思考结束不该把正文块的「流式中」状态一起清掉
        let block_kind = if kind == "think" { "think" } else { "text" };
        if let Some(block) = state.blocks.last_mut() {
            if block.get("stream").and_then(serde_json::Value::as_bool) == Some(true)
                && block.get("kind").and_then(serde_json::Value::as_str) == Some(block_kind)
            {
                block["stream"] = serde_json::json!(false);
            }
        }
        if !ended && !fallback.is_empty() {
            state
                .lines
                .push(serde_json::json!({ "kind": kind, "text": fallback, "at": now }));
            trim_lines(&mut state.lines);
        }
        #[cfg(target_os = "android")]
        STREAM_LAST_WRITE_MS.store(now, std::sync::atomic::Ordering::Relaxed);
        snapshot(&state)
    };
    write_activity_file(&payload);
}

/// 对话流里追加一条结构化块：工具参数 / 工具回执
///
/// `meta` 是这行的抬头（工具名或耗时），前端按 kind 决定怎么排版：
/// round 是细线分隔、args 是代码块、result 是回执摘要。
fn activity_block(kind: &str, text: &str, meta: &str) {
    let payload = {
        let mut state = ACTIVITY.lock().unwrap();
        state.blocks.push(serde_json::json!({
            "kind": kind,
            "text": tail_chars(text, BLOCK_TEXT_MAX),
            "meta": meta,
        }));
        trim_blocks(&mut state.blocks);
        snapshot(&state)
    };
    write_activity_file(&payload);
}

fn trim_lines(lines: &mut Vec<serde_json::Value>) {
    if lines.len() > ACTIVITY_KEEP {
        let drop = lines.len() - ACTIVITY_KEEP;
        lines.drain(0..drop);
    }
}

fn trim_blocks(blocks: &mut Vec<serde_json::Value>) {
    if blocks.len() > BLOCK_KEEP {
        let drop = blocks.len() - BLOCK_KEEP;
        blocks.drain(0..drop);
    }
}

/// 当前动作与流式正文快照（桌面端悬浮窗直接读内存）
pub(crate) fn activity_snapshot() -> serde_json::Value {
    let state = ACTIVITY.lock().unwrap();
    snapshot(&state)
}

#[cfg(target_os = "android")]
fn write_activity_file(payload: &serde_json::Value) {
    let Some(dir) = overlay_dir() else {
        return;
    };
    let tmp = dir.join(format!("{ACTIVITY_FILE}.tmp"));
    if std::fs::write(&tmp, payload.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join(ACTIVITY_FILE));
    }
}

#[cfg(not(target_os = "android"))]
fn write_activity_file(_payload: &serde_json::Value) {}

/// 取字符串尾部若干字（悬浮窗一行放不下整段正文）
fn tail_chars(text: &str, max: usize) -> String {
    // 模型正文常带换行：直接塞进一行会把悬浮窗卡片撑高
    let flat = text.replace(['\n', '\r'], " ");
    let count = flat.chars().count();
    if count <= max {
        return flat;
    }
    let tail: String = flat.chars().skip(count - max).collect();
    format!("…{tail}")
}

/// 做题循环事件 → 悬浮窗动作流
///
/// 这是事件到 UI 的唯一映射点：主控的 `MonitorSink` 与旧逐题链路共用它，
/// 避免两处各写一套「工具叫什么、耗时怎么算」。
pub(crate) fn publish_agent_event(event: &crate::agent_next::progress::AgentEvent) {
    use crate::agent_next::progress::AgentEvent;
    match event {
        // 思考与正文分开流：思考块灰底斜体，正文块宋体
        AgentEvent::Think { text } => activity_stream("think", text),
        AgentEvent::Token { text } => activity_stream("model", text),
        AgentEvent::ModelTurn { .. } => {
            // 一回合结束：两类流定稿。不落任何拼装块——对话流里只有模型说过的话
            activity_stream_end("think", "");
            activity_stream_end("model", "");
        }
        AgentEvent::ToolCall {
            name,
            args,
            ok,
            productive,
            elapsed_ms,
            artifacts,
            detail,
            ..
        } => {
            let mut text = format!("{name} {}", secs(*elapsed_ms));
            if *artifacts > 0 {
                text.push_str(&format!(" 产物 {artifacts}"));
            }
            if !*productive {
                text.push_str(" 无产出");
            }
            activity(if *ok { "tool" } else { "fail" }, &text);
            // 工具真实凭据：模型决定的参数原文 + 执行回执
            if !args.trim().is_empty() {
                activity_block("args", args, name);
            }
            if !detail.trim().is_empty() {
                activity_block("result", detail, name);
            }
        }
        AgentEvent::Verify { ok, detail } => {
            if *ok {
                activity("ok", "验证通过");
            } else {
                let brief = tail_chars(detail, 40);
                activity("fail", &format!("验证未过：{brief}"));
            }
            activity_block("result", detail, "验证");
        }
        AgentEvent::Notice { text } => {
            activity("ctrl", text);
        }
    }
}

fn secs(ms: u64) -> String {
    format!("{:.1}s", ms as f64 / 1000.0)
}

/// 原子写状态：先写 `.tmp` 再 `rename`
///
/// Service 每秒轮询这个文件，如果不原子替换，就可能读到「写了一半的 JSON」。
/// `rename` 在同一文件系统内是原子的，读者要么看到旧内容，要么看到新内容。
#[cfg(target_os = "android")]
pub(crate) fn write_state(payload: serde_json::Value) -> std::io::Result<()> {
    let dir = overlay_dir().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "悬浮窗状态目录未初始化")
    })?;
    let tmp = dir.join(format!("{STATE_FILE}.tmp"));
    std::fs::write(&tmp, payload.to_string())?;
    std::fs::rename(&tmp, dir.join(STATE_FILE))
}

/// 读并清掉「用户点了悬浮窗上的停止」
#[cfg(target_os = "android")]
pub(crate) fn take_stop_request() -> bool {
    let Some(dir) = overlay_dir() else {
        return false;
    };
    let path = dir.join(STOP_FILE);
    if !path.exists() {
        return false;
    }
    if let Err(e) = std::fs::remove_file(&path) {
        crate::diag::log("overlay", &format!("清除停止标志失败: {e}"));
    }
    true
}

/// 读并清掉「用户点了悬浮窗上的提交」
#[cfg(target_os = "android")]
fn take_submit_request() -> bool {
    let Some(dir) = overlay_dir() else {
        return false;
    };
    let path = dir.join(SUBMIT_FILE);
    if !path.exists() {
        return false;
    }
    if let Err(e) = std::fs::remove_file(&path) {
        crate::diag::log("overlay", &format!("清除提交标志失败: {e}"));
    }
    true
}

/// 停在收口处等用户确认提交
///
/// 只有「本次有跳过题」时才会走到这里：题目已经在手机端做不完，
/// 自动交卷等于用空白答案把任务点做成「已完成」，所以把最后一步交给用户。
///
/// 返回 `true` 表示用户点了提交，调用方继续走原有交卷逻辑；
/// 返回 `false` 表示用户点了停止，调用方必须放弃交卷。
#[cfg(target_os = "android")]
pub(crate) async fn wait_manual_submit<F: Fn() -> bool>(should_stop: F) -> bool {
    loop {
        if should_stop() {
            return false;
        }
        if take_submit_request() {
            crate::diag::log("overlay", "收到悬浮窗提交请求");
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

/// 桌面端没有悬浮窗，也没有「跳过」：走到这里说明调用方的判定错了。
/// 直接报错，不给一条「静默自动交卷」的退化路径。
#[cfg(not(target_os = "android"))]
pub(crate) async fn wait_manual_submit<F: Fn() -> bool>(_should_stop: F) -> bool {
    crate::diag::log(
        "overlay",
        "桌面端没有悬浮窗提交按钮：整卷保留暂存，请在网页里手动提交",
    );
    false
}

/// 启动悬浮窗前台服务（`:core` 进程因此被拉起，并在 `onCreate` 里启动 Rust core）
///
/// 没有授权就直接报错：这不是可以降级成「应用内悬浮窗」的功能——应用内悬浮窗
/// 活在 WebView 里，Activity 一被销毁就没了，挡不住需求里要解决的「划掉/被杀」。
///
/// 首帧状态不再由主进程写：同一个文件由 `:core` 独占写入，两个进程同时写会互相覆盖。
pub fn start(app: &tauri::AppHandle) -> Result<()> {
    // 桌面端既没有悬浮窗，也没有需要保活的 `:core`（同进程）：直接放行。
    // 桌面实现里 `status()` 恒为 false，照抄手机端的分支会把每一次队列启动
    // 都判成「尚未授予显示在其他应用上层权限」——2026-11-13 作业/考试页
    // 上那条红色报错就是这么来的。
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        return Ok(());
    }
    #[cfg(target_os = "android")]
    {
        let granted = call(app, |p| p.status())?;
        if !granted {
            return Err(AppError::Overlay(
                "尚未授予「显示在其他应用上层」权限，请先在刷课页点「去授权」".into(),
            ));
        }
        call(app, |p| p.start())
    }
}

/// 恢复最近任务列表
///
/// 撤窗由 `:core` 自己完成（队列全部结束就写 `state=finished`），
/// 这里只负责把主界面重新放回最近任务。
pub fn stop(app: &tauri::AppHandle) {
    if let Err(e) = call(app, |p| p.lock_task(false)) {
        crate::diag::log("overlay", &format!("恢复最近任务失败: {e}"));
    }
}

/// 是否已授予悬浮窗权限
pub fn status(app: &tauri::AppHandle) -> Result<bool> {
    call(app, |p| p.status())
}

/// 跳系统设置申请悬浮窗权限
pub fn request_permission(app: &tauri::AppHandle) -> Result<()> {
    call(app, |p| p.request_permission())
}

/// 把最近任务列表里的本应用隐藏（true）/ 恢复（false）
pub fn lock_task(app: &tauri::AppHandle, exclude: bool) -> Result<()> {
    call(app, move |p| p.lock_task(exclude))
}

/// 应用私有目录（Kotlin 的 `filesDir`）的绝对路径
///
/// 跨进程通道必须落在同一个目录里，而 Rust 侧没有任何办法自行算出 `filesDir`：
/// `app_data_dir()` 是 `getDataDir()`（Tauri 的 android 实现直接返回 `activity.dataDir`），
/// 即 `/data/user/0/<包名>`；`filesDir` 是它的 `files` 子目录。
/// 所以目录只由 Android 侧给出，Rust 不再猜。
#[cfg(target_os = "android")]
pub fn files_dir(app: &tauri::AppHandle) -> Result<std::path::PathBuf> {
    call(app, |p| p.files_dir()).map(std::path::PathBuf::from)
}

/// 悬浮窗的整帧状态
///
/// 字段就是窗口要画的每一个元素，Kotlin 侧只做排版、不做语义推断：
///
/// - `progress`/`duration` 当前视频的已看秒数与总秒数 → 主数字、进度条、剩余时间
/// - `ticking`  当前条目是否真的在推进；为 false 时 Service 不插值，数字就停住
/// - `stalled`/`stalled_secs` 上报已停止以及停了多久，Service 用红字提示
/// - `speed` 播放倍速，Service 插值时同样要乘上它
/// - `rest_until` 强制休息的截止时间戳，Service 自己算倒计时
#[cfg(target_os = "android")]
pub(crate) fn overlay_payload(
    snapshot: &crate::models::StudyQueueSnapshot,
    seq: u64,
) -> serde_json::Value {
    use crate::models::QueueStatus;

    let now = crate::store::now_unix();
    let current = snapshot
        .current_index
        .and_then(|index| snapshot.items.get(index));
    // 允许预测，但只在一个心跳间隔的窗口内预测：
    // 进度 = 上次被服务端接受的进度 + (现在 - 那次上报) × 倍速；
    // 一旦「现在 - 那次上报」超出 2×间隔+10 秒，就不再有理由相信它还在走，
    // 立刻翻成停滞并停住数字。否则上报早停了，窗口还会自己爬到视频结束。
    let (progress, duration, ticking, stalled_secs) = match current {
        Some(item) if snapshot.running && item.status == QueueStatus::Running => {
            let fresh = beat_fresh(item, now);
            let beat_age = if item.last_beat_at > 0 {
                (now - item.last_beat_at).max(0)
            } else {
                0
            };
            if fresh {
                let predicted = item.progress + ((beat_age as f64) * snapshot.speed).floor() as i64;
                (item.duration.min(predicted), item.duration, true, 0)
            } else {
                (item.progress, item.duration, false, beat_age)
            }
        }
        Some(item) => (item.progress, item.duration, false, 0),
        None => (0, 0, false, 0),
    };

    // 悬浮窗「大字播报」要一行历史摘要：已完成 / 总任务点。
    // 只数 Done：Resting / FaceRequired 都还没完成，算进去会让摘要虚高。
    let done = snapshot
        .items
        .iter()
        .filter(|item| item.status == QueueStatus::Done)
        .count();

    serde_json::json!({
        "seq": seq,
        "mode": "study",
        "state": if ticking { "running" } else { "stalled" },
        "progress": progress,
        "duration": duration,
        "rest_until": snapshot.rest_until.unwrap_or(0),
        "running": snapshot.running,
        "live": true,
        "ticking": ticking,
        "stalled": !ticking && snapshot.running && current.is_some(),
        "stalled_secs": stalled_secs,
        "speed": snapshot.speed,
        "done": done,
        "total": snapshot.items.len(),
    })
}

/// 答题队列的悬浮窗帧
///
/// 答题没有「上报心跳」这种节律，所以不画进度条，只给两个可核对的事实：
/// 已经交了几份卷子、当前这份卷子答到第几题。`state` 固定为 running，
/// 队列结束后由 `publish_loop` 统一写 finished 撤窗。
#[cfg(target_os = "android")]
pub(crate) fn answer_payload(
    snapshot: &crate::models::AnswerQueueSnapshot,
    seq: u64,
) -> serde_json::Value {
    use crate::models::AnswerStatus;

    let total = snapshot.items.len();
    // 已交卷与「服务端判定已完成、无需再答」都算完成：
    // 悬浮窗上的分母是任务点总数，跳过的不该被算成没做完
    let done = snapshot
        .items
        .iter()
        .filter(|item| matches!(item.status, AnswerStatus::Done | AnswerStatus::Skipped))
        .count();
    let failed = snapshot
        .items
        .iter()
        .filter(|item| item.status == AnswerStatus::Failed)
        .count();
    let current = snapshot
        .current_index
        .and_then(|index| snapshot.items.get(index));
    let (title, answered, questions) = match current {
        Some(item) => (item.title.clone(), item.answered, item.total),
        None => (String::new(), 0, 0),
    };

    serde_json::json!({
        "seq": seq,
        "mode": "answer",
        "state": "running",
        "running": snapshot.running,
        "live": true,
        "course": snapshot.course_name,
        "title": title,
        "done": done,
        "failed": failed,
        "total": total,
        "answered": answered,
        "questions": questions,
        "skipped": snapshot.skipped,
        "can_submit": snapshot.skipped > 0 && snapshot.running,
        "error": snapshot.error.clone().unwrap_or_default(),
    })
}

/// 人才呀作业答题的悬浮窗帧
///
/// 作业是一次性任务：主数字是「本卷已答 / 本卷题数」，
/// 脚注说明是否已提交。没有可插值的连续量，数字只随快照变化。
#[cfg(target_os = "android")]
pub(crate) fn homework_payload(
    snapshot: &crate::models::RenCaiYaHomeworkQueueSnapshot,
    seq: u64,
) -> serde_json::Value {
    serde_json::json!({
        "seq": seq,
        "mode": "homework",
        "state": "running",
        "running": snapshot.running,
        "live": true,
        "course": snapshot.course_name,
        "title": snapshot.homework_name,
        "answered": snapshot.answered,
        "questions": snapshot.total,
        "submitted": snapshot.submitted,
        "error": snapshot.error.clone().unwrap_or_default(),
    })
}

/// 学习通「作业/考试」队列的悬浮窗帧
///
/// 复用 Kotlin 侧已有的 `homework` 模式（大字=已答题数、分母=题数、脚注=提交状态），
/// 不新增窗口形态。一次可能排了好几份作业，所以数字是「整批累计」：
/// 用户关心的是这批作业还剩多少题，而不是当前是哪一份。
#[cfg(target_os = "android")]
pub(crate) fn work_payload(
    snapshot: &crate::models::WorkQueueSnapshot,
    seq: u64,
) -> serde_json::Value {
    let questions: usize = snapshot.items.iter().map(|i| i.questions).sum();
    let answered: usize = snapshot.items.iter().map(|i| i.answered).sum();
    let submitted = !snapshot.items.is_empty() && snapshot.items.iter().all(|i| i.submitted);
    let title = snapshot
        .current_index
        .and_then(|index| snapshot.items.get(index))
        .map(|item| item.title.clone())
        .unwrap_or_default();

    serde_json::json!({
        "seq": seq,
        "mode": "homework",
        "state": "running",
        "running": snapshot.running,
        "live": true,
        "course": snapshot.course_name,
        "title": title,
        "answered": answered,
        "questions": questions,
        "submitted": submitted,
        "skipped": snapshot.skipped,
        "can_submit": snapshot.skipped > 0 && snapshot.running,
        "error": snapshot.error.clone().unwrap_or_default(),
    })
}

/// 问卷队列的悬浮窗帧：复用 `homework` 模式（已答/题数/提交状态）
#[cfg(target_os = "android")]
pub(crate) fn survey_payload(
    snapshot: &crate::models::SurveyQueueSnapshot,
    seq: u64,
) -> serde_json::Value {
    serde_json::json!({
        "seq": seq,
        "mode": "homework",
        "state": "running",
        "running": snapshot.running,
        "live": true,
        "course": snapshot.course_name,
        "title": "问卷作答",
        "answered": snapshot.answered,
        "questions": snapshot.total,
        "submitted": snapshot.submitted,
        "skipped": snapshot.skipped,
        "can_submit": snapshot.skipped > 0 && snapshot.running,
        "error": snapshot.error.clone().unwrap_or_default(),
    })
}

/// 随堂练习队列的悬浮窗帧：复用 `homework` 模式
#[cfg(target_os = "android")]
pub(crate) fn quiz_payload(
    snapshot: &crate::models::QuizQueueSnapshot,
    seq: u64,
) -> serde_json::Value {
    serde_json::json!({
        "seq": seq,
        "mode": "homework",
        "state": "running",
        "running": snapshot.running,
        "live": true,
        "course": snapshot.course_name,
        "title": "随堂练习",
        "answered": snapshot.answered,
        "questions": snapshot.total,
        "submitted": snapshot.submitted,
        "skipped": snapshot.skipped,
        "can_submit": snapshot.skipped > 0 && snapshot.running,
        "error": snapshot.error.clone().unwrap_or_default(),
    })
}

/// 人才呀刷课队列的悬浮窗帧
///
/// 复用 `study` 形态：主数字是当前章节的已看 / 总时长，
/// 历史摘要给「已完成 x / y 节」。人才呀是一次性把整节置 100%，
/// 没有学习通那种心跳节律，所以不做停滞判定。
#[cfg(target_os = "android")]
pub(crate) fn rencaiya_study_payload(
    snapshot: &crate::models::RenCaiYaStudyQueueSnapshot,
    seq: u64,
) -> serde_json::Value {
    let now = crate::store::now_unix();
    let current = snapshot
        .items
        .iter()
        .find(|item| item.status == "running");
    let (progress, duration, ticking) = match current {
        Some(item) => {
            let duration = item.duration_secs.max(0);
            if duration <= 0 {
                (0, 0, false)
            } else if snapshot.running && item.last_beat_at > 0 {
                // 与学习通一致：以最近一次被服务端接受的秒数为基准，按墙钟外推。
                // 人才呀的心跳是 30 秒一条，不预测的话窗口会看起来卡住。
                // 倍速同样只放大增量，不改心跳间隔。
                let age = (now - item.last_beat_at).max(0) as f64;
                let predicted =
                    (item.learned_secs as f64 + age * snapshot.speed).floor() as i64;
                (predicted.clamp(0, duration), duration, true)
            } else {
                (item.learned_secs.clamp(0, duration), duration, false)
            }
        }
        None => (0, 0, false),
    };
    let done = snapshot
        .items
        .iter()
        .filter(|item| item.status == "done")
        .count();

    serde_json::json!({
        "seq": seq,
        "mode": "study",
        "state": "running",
        "progress": progress,
        "duration": duration,
        "rest_until": 0,
        "running": snapshot.running,
        "live": true,
        "ticking": ticking,
        "stalled": false,
        "stalled_secs": 0,
        "speed": snapshot.speed,
        "done": done,
        "total": snapshot.items.len(),
    })
}

/// 「最近一次上报」是否还落在信任窗口内
///
/// 窗口 = 2 × 卡片下发的 `reportTimeInterval` + 10 秒：
/// - 正常节奏下两次心跳间隔正好是 `interval`，留出一整个间隔的余量吸收
///   重试预算（12 秒）、调度抖动与解冻补齐；
/// - 超过 2 个间隔还没成功上报，就不是「慢」，而是「停了」。
///
/// `report_interval` 来自卡片 defaults，缺省 60 秒；每门课可能不同。
#[cfg(target_os = "android")]
pub(crate) fn beat_fresh(item: &crate::models::StudyQueueItem, now: i64) -> bool {
    if item.last_beat_at <= 0 {
        return false;
    }
    let interval = if item.report_interval > 0 {
        item.report_interval
    } else {
        60
    };
    (now - item.last_beat_at).max(0) <= 2 * interval + 10
}
