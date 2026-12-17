//! 科研助手 Tauri 命令（6 个，与前端契约一一对应）
//!
//! 状态独立：ResearchStore 与 Runtime 都是独立 manage 的实例，
//! 不与 AppState / ai_store 交叉。

use crate::error::{AppError, Result};
use crate::research::agent::{self, ResearchEvent};
use crate::research::config::{ConfigView, ResearchStore};
use crate::research::Runtime;
use base64::Engine;
use serde::Deserialize;
use serde_json::Value;
use tauri::{AppHandle, Manager, State};

fn data_root(store: &ResearchStore) -> Result<std::path::PathBuf> {
    // 科研助手的共享数据根（原始响应快照、本地索引）；会话工程文件夹不在这里
    Ok(store.data_dir()?.join("research"))
}

/// 会话工程目录的根：`<账号目录>/project_data/<会话 id>/`
fn project_root(store: &ResearchStore) -> Result<std::path::PathBuf> {
    Ok(store.data_dir()?.join("project_data"))
}

#[tauri::command]
pub fn research_get_config(store: State<'_, ResearchStore>) -> Result<ConfigView> {
    store.view()
}

#[tauri::command]
pub fn research_save_sources(
    store: State<'_, ResearchStore>,
    sources: Vec<String>,
) -> Result<ConfigView> {
    store.save_sources(sources)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchChatRequest {
    pub need: String,
    /// 不传 = 新建会话；传已有 id = 续聊（重建该会话的上下文与文献池，上下文隔离）
    pub session_id: Option<String>,
    /// 本次随消息带上的上传文件（research_upload_file 的返回值子集）：
    /// rel/kind/parsed_rel/chars——解析摘要注入用户消息，图片转多模态内容
    #[serde(default)]
    pub files: Vec<Value>,
}

/// 上传一个文件：原样落盘 workspace/uploads/，并按格式解析出文本
/// （PDF/Word/PPT/xlsx/文本/压缩包；图片走多模态不解析）。data = base64（可带 data: 前缀）。
#[tauri::command]
pub fn research_upload_file(
    store: State<'_, ResearchStore>,
    session_id: String,
    filename: String,
    data: String,
) -> Result<Value> {
    let payload = data
        .trim()
        .split_once("base64,")
        .map(|(_, b)| b.trim())
        .unwrap_or(data.trim());
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .map_err(|e| AppError::Api(format!("上传数据不是合法 base64：{e}")))?;
    crate::research::uploads::save_and_parse(&project_root(&store)?, &session_id, &filename, &bytes)
}

/// 读一个文件为 data URL（文档面板图片预览；上限 20MB）。rel 为工程文件夹相对路径。
#[tauri::command]
pub fn research_read_data_url(
    store: State<'_, ResearchStore>,
    session_id: String,
    rel: String,
) -> Result<Value> {
    let path = crate::research::fsops::resolve(&project_root(&store)?, &session_id, &rel)?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string();
    let url = crate::research::uploads::data_url(&path, &name)?;
    Ok(serde_json::json!({ "dataUrl": url }))
}

/// 按需解析工作区文档（docx/pptx）为文本，供文档面板预览——
/// 智能体自己产出的文档没有上传时的 .parsed 解析文本，预览走这条实时解析。
#[tauri::command]
pub fn research_read_doc_text(
    store: State<'_, ResearchStore>,
    session_id: String,
    rel: String,
) -> Result<Value> {
    let path = crate::research::fsops::resolve(&project_root(&store)?, &session_id, &rel)?;
    let bytes = std::fs::read(&path)
        .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", path.display())))?;
    if bytes.len() > 50 * 1024 * 1024 {
        return Err(AppError::Api("文档超过 50MB 解析上限".into()));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let text = match ext.as_str() {
        "docx" => crate::research::uploads::docx_text(&bytes)?,
        "pptx" => crate::research::uploads::pptx_text(&bytes)?,
        other => return Err(AppError::Api(format!("不支持文档解析的格式：.{other}"))),
    };
    Ok(serde_json::json!({ "content": text, "chars": text.chars().count() }))
}

/// 按需解析工作区表格文件（xlsx/xls）为结构化工作表，供文档面板表格预览。
/// 上限 500 行 × 60 列每表，防止 result 类大文件撑爆载荷；超出如实截断。
#[tauri::command]
pub fn research_read_sheet(
    store: State<'_, ResearchStore>,
    session_id: String,
    rel: String,
) -> Result<Value> {
    let path = crate::research::fsops::resolve(&project_root(&store)?, &session_id, &rel)?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "xlsx" | "xls") {
        return Err(AppError::Api(format!("不支持表格解析的格式：.{ext}")));
    }
    let sheets = crate::research::uploads::xlsx_sheets(&path, 500, 60)?;
    Ok(serde_json::json!({
        "sheets": sheets
            .into_iter()
            .map(|s| serde_json::json!({ "name": s.name, "rows": s.rows }))
            .collect::<Vec<_>>(),
        "truncated": "超过 500 行或 60 列的工作表已截断（完整数据用 Python 读）",
    }))
}

/// 会话核心：新建/续聊判定 → 上传文件清单 → 拉起 agent::run。
/// Tauri 命令与开放接口（HTTP）共用这一份；HTTP 路径传丢弃型 Channel，事件走 events.jsonl。
pub fn chat_core(
    app: &AppHandle,
    req: ResearchChatRequest,
    channel: tauri::ipc::Channel<ResearchEvent>,
) -> Result<String> {
    // 一次性解构（req.files 的部分移动会让逐字段借用失效）
    let ResearchChatRequest { need: req_need, session_id: req_session, files: req_files } = req;
    let need = req_need.trim().to_string();
    // 仅上传附件不带文字是合法用法（豆包式）：只拦「既没文字也没文件」
    if need.is_empty() && req_files.is_empty() {
        return Err(AppError::Api("研究需求不能为空".into()));
    }
    let store = app.state::<ResearchStore>();
    let runtime = app.state::<Runtime>();
    let cfg = store.load()?;
    // 新建/续聊判定按「有无历史」而不是按 id 是否传入：前端为带附件的新会话先生成 id
    // （上传落盘需要目录），无历史的 id 就地建会话；有历史才是续聊（上下文隔离不破坏）
    let was_existing = req_session.is_some();
    let session_id = req_session
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(crate::research::session::new_session_id);
    let has_history = crate::research::session::has_history(&project_root(&store)?, &session_id)?;
    let resume = was_existing && has_history;

    // 同 id 已在跑就拒绝；重跑同会话前先 research_stop 再等前端收尾
    let Some(stop) = runtime.try_register(&session_id) else {
        return Err(AppError::Api("该会话已在运行中".into()));
    };

    let root = data_root(&store)?;
    let project = project_root(&store)?;
    let tool_toggles = crate::ai_store::AiStore::new().load_tool_toggles()?.research;
    let sid = session_id.clone();
    // 沙箱句柄：模式是全局偏好，审批通道要传进循环里发起/等待
    let perm = runtime.mode.clone();
    let approvals = runtime.approvals.clone();
    runtime.hub.open(&session_id, channel);
    let channel = crate::research::ResearchChannel::new(runtime.hub.clone(), session_id.clone());
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = agent::run(agent::RunParams {
            cfg: &cfg,
            root: &root,
            project: &project,
            session_id: sid.clone(),
            need,
            resume,
            files: req_files,
            stop,
            perm,
            approvals,
            app: app_handle.clone(),
            tool_toggles,
            channel,
        })
        .await;
        let rt = app_handle.state::<Runtime>();
        rt.unregister(&sid);
        // 收工时把该会话遗留的待审批清掉（按拒绝处理），不让前端审批卡悬挂
        rt.approvals.cancel_session(&sid);
        rt.hub.close(&sid);
        // 失败经 Error 事件已由循环推送，这里补一条诊断日志
        if let Err(e) = result {
            crate::diag::log("research", &format!("会话 {sid} 异常结束: {e}"));
        }
    });
    Ok(session_id)
}

/// 启动一次研究会话：立即返回 session_id，过程经 Channel 推送事件。
/// 同一会话不允许并发跑两份（Runtime 注册互斥）。
#[tauri::command]
pub async fn research_chat(
    app: AppHandle,
    req: ResearchChatRequest,
    channel: tauri::ipc::Channel<ResearchEvent>,
) -> Result<Value> {
    chat_core(&app, req, channel).map(Value::String)
}

/// 开放接口状态（设置页卡片）：端口 + 接入令牌
#[tauri::command]
pub fn research_open_api_status(app: AppHandle) -> Result<Value> {
    Ok(crate::research::open_api::status(&app))
}

#[tauri::command]
pub fn research_stop(runtime: State<'_, Runtime>, session_id: String) -> Result<()> {
    runtime.stop(&session_id);
    // 正在等审批的工具调用一并解除（按拒绝），循环不会挂在无人应答的通道上
    runtime.approvals.cancel_session(&session_id);
    runtime.hub.clear_session_approvals(&session_id);
    Ok(())
}

#[tauri::command]
pub fn research_attach(
    runtime: State<'_, Runtime>,
    session_id: String,
    channel: tauri::ipc::Channel<ResearchEvent>,
) -> Result<Value> {
    let Some(snapshot) = runtime.hub.subscribe(&session_id, channel.clone()) else {
        return Ok(serde_json::json!({ "running": false }));
    };
    let _ = channel.send(ResearchEvent::Attached {
        round: snapshot.round,
        streaming: snapshot.streaming,
    });
    for (id, name, brief) in snapshot.pending_approvals {
        let _ = channel.send(ResearchEvent::Approval { id, name, brief });
    }
    Ok(serde_json::json!({ "running": true }))
}

// ---------- 项目沙箱：审批模式与回填 ----------

#[tauri::command]
pub fn research_permission_get(runtime: State<'_, Runtime>) -> u8 {
    runtime.mode()
}

#[tauri::command]
pub fn research_permission_set(runtime: State<'_, Runtime>, mode: u8) -> Result<()> {
    if mode > crate::research::PERM_FULL {
        return Err(AppError::Api("未知审批模式".into()));
    }
    runtime.set_mode(mode);
    Ok(())
}

/// 前端审批卡的允许/拒绝；返回 false 表示该审批已不存在（超时或会话结束）
#[tauri::command]
pub fn research_approve(runtime: State<'_, Runtime>, id: String, allow: bool) -> Result<bool> {
    let ok = runtime.approvals.resolve(&id, allow);
    if ok {
        runtime.hub.clear_approval(&id);
    }
    Ok(ok)
}

#[tauri::command]
pub fn research_list_sessions(
    store: State<'_, ResearchStore>,
) -> Result<Vec<crate::research::session::SessionMeta>> {
    crate::research::session::list(&project_root(&store)?)
}

/// 本会话的持久笔记（研究设计 / 假设 / 论据与结论 / 关键灵感；研究面板「研究设计」页）
#[tauri::command]
pub fn research_get_keys(
    store: State<'_, ResearchStore>,
    session_id: String,
) -> Result<Vec<crate::research::session::KeyNote>> {
    crate::research::session::key_read_all(&project_root(&store)?, &session_id)
}

#[tauri::command]
pub fn research_get_session(
    store: State<'_, ResearchStore>,
    session_id: String,
) -> Result<Vec<Value>> {
    crate::research::session::get(&project_root(&store)?, &session_id)
}

/// 本会话的文献池快照（研究面板数据源；上下文按会话隔离）
#[tauri::command]
pub fn research_get_pool(store: State<'_, ResearchStore>, session_id: String) -> Result<Value> {
    crate::research::session::read_pool(&project_root(&store)?, &session_id)
}

#[tauri::command]
pub fn research_rename_session(
    store: State<'_, ResearchStore>,
    session_id: String,
    title: String,
) -> Result<()> {
    let title = title.trim().to_string();
    if title.is_empty() {
        return Err(AppError::Api("会话标题不能为空".into()));
    }
    crate::research::session::rename(&project_root(&store)?, &session_id, &title)
}

#[tauri::command]
pub fn research_pin_session(
    store: State<'_, ResearchStore>,
    session_id: String,
    pinned: bool,
) -> Result<()> {
    crate::research::session::set_pinned(&project_root(&store)?, &session_id, pinned)
}

/// 正在运行的会话不允许删除
#[tauri::command]
pub async fn research_delete_session(
    runtime: State<'_, Runtime>,
    store: State<'_, ResearchStore>,
    session_id: String,
) -> Result<()> {
    if runtime.is_running(&session_id) {
        return Err(AppError::Api("会话正在运行，先停止再删除".into()));
    }
    crate::knowledge::delete_session_safely(&project_root(&store)?, &session_id).await
}

/* ---------- 工程文件夹文件操作（文件树 / 编辑器 / 资源管理器定位） ---------- */

#[tauri::command]
pub fn research_list_dir(
    store: State<'_, ResearchStore>,
    session_id: String,
    rel: String,
) -> Result<Vec<crate::research::fsops::Entry>> {
    crate::research::fsops::list_dir(&project_root(&store)?, &session_id, &rel)
}

#[tauri::command]
pub fn research_read_file(
    store: State<'_, ResearchStore>,
    session_id: String,
    rel: String,
) -> Result<serde_json::Value> {
    crate::research::fsops::read_file(&project_root(&store)?, &session_id, &rel)
}

#[tauri::command]
pub fn research_write_file(
    store: State<'_, ResearchStore>,
    session_id: String,
    rel: String,
    content: String,
) -> Result<serde_json::Value> {
    crate::research::fsops::write_file(&project_root(&store)?, &session_id, &rel, &content)
}

#[tauri::command]
pub fn research_rename_file(
    store: State<'_, ResearchStore>,
    session_id: String,
    rel: String,
    new_name: String,
) -> Result<()> {
    crate::research::fsops::rename_file(&project_root(&store)?, &session_id, &rel, &new_name)
}

#[tauri::command]
pub fn research_delete_file(
    store: State<'_, ResearchStore>,
    session_id: String,
    rel: String,
) -> Result<()> {
    crate::research::fsops::delete_file(&project_root(&store)?, &session_id, &rel)
}

#[tauri::command]
pub fn research_reveal(
    store: State<'_, ResearchStore>,
    session_id: String,
    rel: String,
) -> Result<()> {
    crate::research::fsops::reveal(&project_root(&store)?, &session_id, &rel)
}

/* ---------- 内嵌浏览器（主窗口子 webview） ---------- */

#[tauri::command]
pub fn research_web_attach(
    app: tauri::AppHandle,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Result<()> {
    crate::research::webview::attach(&app, x, y, w, h)
}

#[tauri::command]
pub fn research_web_bounds(app: tauri::AppHandle, x: i32, y: i32, w: i32, h: i32) -> Result<()> {
    crate::research::webview::bounds(&app, x, y, w, h)
}

#[tauri::command]
pub fn research_web_hide(app: tauri::AppHandle) -> Result<()> {
    crate::research::webview::hide(&app)
}

#[tauri::command]
pub fn research_web_detach(app: tauri::AppHandle) -> Result<()> {
    crate::research::webview::detach(&app)
}

#[tauri::command]
pub fn research_web_navigate(app: tauri::AppHandle, url: String) -> Result<()> {
    crate::research::webview::navigate(&app, &url)
}

#[tauri::command]
pub fn research_web_back(app: tauri::AppHandle) -> Result<()> {
    crate::research::webview::back(&app)
}

#[tauri::command]
pub fn research_web_forward(app: tauri::AppHandle) -> Result<()> {
    crate::research::webview::forward(&app)
}

#[tauri::command]
pub fn research_web_reload(app: tauri::AppHandle) -> Result<()> {
    crate::research::webview::reload(&app)
}

#[tauri::command]
pub fn research_web_capture_toggle(app: tauri::AppHandle, on: bool) -> Result<()> {
    crate::research::webview::capture_toggle(&app, on)
}

#[tauri::command]
pub fn research_web_capture_open(app: tauri::AppHandle) -> Result<()> {
    crate::research::webview::capture_open(&app)
}

#[tauri::command]
pub fn research_web_capture_status() -> Result<Value> {
    let st = crate::capture::status();
    Ok(serde_json::json!({ "on": st.on, "count": st.count, "file": st.file }))
}

/* ---------- 模块管理（热安装第三方工具链，如 Lean 4） ---------- */

use crate::research::mod_store::{self, ModEvent, ModStatus};

#[tauri::command]
pub fn research_mod_status() -> Result<Vec<ModStatus>> {
    Ok(mod_store::status())
}

/// 热安装：后台任务跑（下载几百 MB + 解压），进度与日志经 Channel 实时推送
#[tauri::command]
pub async fn research_mod_install(
    module: String,
    channel: tauri::ipc::Channel<ModEvent>,
) -> Result<()> {
    mod_store::validate_name(&module)?;
    let sid = module.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = mod_store::install(&module, channel).await {
            crate::diag::log("research", &format!("模块 {sid} 安装失败: {e}"));
        }
    });
    Ok(())
}

#[tauri::command]
pub fn research_mod_remove(module: String) -> Result<()> {
    mod_store::validate_name(&module)?;
    mod_store::remove(&module)
}

#[tauri::command]
pub fn research_mod_stop(module: String) -> Result<()> {
    mod_store::validate_name(&module)?;
    mod_store::request_stop(&module);
    Ok(())
}

#[tauri::command]
pub fn research_mod_logs(module: String) -> Result<Vec<String>> {
    mod_store::validate_name(&module)?;
    mod_store::logs_tail(&module, 200)
}

// 命令注册统一在 lib.rs 的 invoke_handler 里逐个列出（与全项目其它模块一致）；
// 这里不再维护第二份 generate_handler 汇总，避免两处注册表漂移导致命令"不存在"。
