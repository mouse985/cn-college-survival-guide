//! 科研助手开放接口：本机 HTTP 服务（第三方 AI / 软件的接入层）。
//!
//! 目标：软件不仅人可以用，AI 也可以用。外部智能体经这组端点驱动科研助手：
//! 发起对话（可带附件）、读取对话内容与文献池/笔记、完整读写会话工程文件、
//! 订阅事件流（SSE）。端点全部是薄适配：鉴权 → 调 research 模块现成函数 →
//! 回 JSON/SSE；业务逻辑（新建/续聊判定、上传解析、路径越界校验）都在原模块。
//!
//! 安全口径：只监听 127.0.0.1；每个请求必须带 Bearer 令牌（首次启动生成 32 位
//! hex，存科研数据根 `research/open_api.json`，设置页可查看）。按用户要求授予
//! 第三方完整读写权限——令牌即全权，因此只绑回环地址、不监听局域网。

use crate::error::{AppError, Result};
use crate::research::session;
use base64::Engine;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tauri::Manager;

static PORT: OnceLock<u16> = OnceLock::new();

/// 固定发现端口（9224 是浏览器标签管理，这里顺延）；被占回退随机并落盘实际端口
pub const RESEARCH_API_PORT: u16 = 9226;

// ---------- 令牌与端口发现 ----------

fn info_path(app: &tauri::AppHandle) -> Result<PathBuf> {
    let store = app.state::<crate::research::config::ResearchStore>();
    Ok(store.data_dir()?.join("research").join("open_api.json"))
}

fn load_or_create_token(app: &tauri::AppHandle) -> Result<String> {
    let path = info_path(app)?;
    if let Ok(text) = std::fs::read_to_string(&path) {
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            if let Some(t) = v["token"].as_str() {
                if t.len() >= 16 {
                    return Ok(t.to_string());
                }
            }
        }
    }
    let mut buf = [0u8; 16];
    getrandom::getrandom(&mut buf)
        .map_err(|e| AppError::Store(format!("生成接入令牌失败: {e}")))?;
    let token: String = buf.iter().map(|b| format!("{b:02x}")).collect();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Io(format!("创建科研数据目录失败: {e}")))?;
    }
    // 端口这里先占位（bind 成功后会重写），令牌是主体
    std::fs::write(&path, serde_json::to_string_pretty(&json!({ "token": token, "port": RESEARCH_API_PORT })).unwrap())
        .map_err(|e| AppError::Io(format!("写入 open_api.json 失败: {e}")))?;
    Ok(token)
}

/// 状态摘要（设置页卡片）：服务是否在跑、端口、令牌（完整——本机用户自己看）
pub fn status(app: &tauri::AppHandle) -> Value {
    let port = PORT.get().copied();
    let token = load_or_create_token(app).unwrap_or_default();
    json!({
        "running": port.is_some(),
        "port": port,
        "token": token,
        "endpoints": [
            "POST /research/sessions（{need, files?:[{name, data(base64)}], sessionId?}）",
            "GET  /research/sessions",
            "GET  /research/sessions/{id}/events?after=N（含 running 标记）",
            "GET  /research/sessions/{id}/stream（SSE 事件流）",
            "GET  /research/sessions/{id}/messages（OpenAI 格式全文）",
            "GET  /research/sessions/{id}/pool（文献池）",
            "GET  /research/sessions/{id}/keys（持久笔记）",
            "POST /research/sessions/{id}/stop",
            "GET  /research/sessions/{id}/files?rel=（列目录）",
            "GET  /research/sessions/{id}/file?rel=（读文本，≤1MB）",
            "PUT  /research/sessions/{id}/file（{rel, content}）",
            "DELETE /research/sessions/{id}/file?rel=",
            "GET  /help",
        ],
    })
}

// ---------- 启动 ----------

/// 幂等启动：绑定成功后把实际端口写回 open_api.json（外部工具读它做发现）
pub fn ensure_server(app: tauri::AppHandle) -> Result<u16> {
    if let Some(p) = PORT.get() {
        return Ok(*p);
    }
    let token = load_or_create_token(&app)?;
    let listener = TcpListener::bind(("127.0.0.1", RESEARCH_API_PORT))
        .or_else(|_| TcpListener::bind("127.0.0.1:0"))
        .map_err(|e| AppError::Store(format!("科研开放接口端口绑定失败：{e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| AppError::Store(format!("科研开放接口端口：{e}")))?
        .port();
    PORT.set(port).ok();
    let path = info_path(&app)?;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(
        &path,
        serde_json::to_string_pretty(&json!({ "token": token, "port": port })).unwrap(),
    );
    std::thread::Builder::new()
        .name("q-research-openapi".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let a = app.clone();
                let t = token.clone();
                std::thread::spawn(move || {
                    let _ = serve(&mut s, &a, &t);
                });
            }
        })
        .map_err(|e| AppError::Store(format!("科研开放接口线程：{e}")))?;
    crate::diag::log("research", &format!("开放接口已启动：127.0.0.1:{port}"));
    Ok(port)
}

// ---------- HTTP 基础 ----------

struct Request {
    method: String,
    path: String,
    query: String,
    #[allow(dead_code)]
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

/// 读取一个完整请求：按 Content-Length 收齐 body（上传的 base64 可能上百 MB，
/// 不能像 browser.rs 那样一次 read 了事）
fn read_request(stream: &mut TcpStream) -> std::io::Result<Request> {
    stream.set_read_timeout(Some(std::time::Duration::from_secs(10)))?;
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 16384];
    // 读到头结束（\r\n\r\n）
    let head_end = loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "连接中断"));
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_head_end(&buf) {
            break pos;
        }
        if buf.len() > 1024 * 1024 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "请求头过大"));
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.lines();
    let first = lines.next().unwrap_or("").to_string();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    let content_length: usize = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    if content_length > 300 * 1024 * 1024 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "请求体超过 300MB"));
    }
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_length);
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target, String::new()),
    };
    Ok(Request { method, path, query, headers, body })
}

fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| v.to_string())
    })
}

fn reply(stream: &mut TcpStream, code: u16, ctype: &str, body: &str) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {code} OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())
}

fn reply_json(stream: &mut TcpStream, code: u16, v: &Value) -> std::io::Result<()> {
    reply(stream, code, "application/json; charset=utf-8", &v.to_string())
}

fn err_json(stream: &mut TcpStream, code: u16, msg: &str) -> std::io::Result<()> {
    reply_json(stream, code, &json!({ "ok": false, "error": msg }))
}

fn url_decode(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(p) = rest.find('%') {
        out.push_str(&rest[..p]);
        let hex = &rest[p + 1..];
        if hex.len() >= 2 {
            if let Ok(b) = u8::from_str_radix(&hex[..2], 16) {
                out.push(b as char);
                rest = &hex[2..];
                continue;
            }
        }
        out.push('%');
        rest = &rest[p + 1..];
    }
    out.push_str(rest);
    out
}

// ---------- 服务主体 ----------

fn serve(stream: &mut TcpStream, app: &tauri::AppHandle, token: &str) -> std::io::Result<()> {
    let req = match read_request(stream) {
        Ok(r) => r,
        Err(e) => {
            return err_json(stream, 400, &format!("请求解析失败：{e}"));
        }
    };
    // SSE 需要长连接关掉读超时之外的特殊处理：read_request 已收齐 body，这里只写
    stream.set_read_timeout(None).ok();

    // 鉴权：Authorization: Bearer <token> 或 ?token=
    let auth_ok = req
        .headers
        .iter()
        .find(|(k, _)| k == "authorization")
        .and_then(|(_, v)| v.strip_prefix("Bearer "))
        .map(|t| t.trim() == token)
        .unwrap_or(false)
        || param(&req.query, "token").map(|t| t == token).unwrap_or(false);
    if !auth_ok {
        return err_json(
            stream,
            401,
            "缺少或错误的接入令牌：请求头带 Authorization: Bearer <token>，令牌在科研助手设置页查看",
        );
    }

    let seg: Vec<&str> = req.path.split('/').filter(|s| !s.is_empty()).collect();
    // 路由：/help /status /research/... /ui/...（第二刀接入）
    match (req.method.as_str(), seg.as_slice()) {
        ("GET", ["help"]) => reply_json(stream, 200, &help_json()),
        ("GET", ["status"]) => reply_json(stream, 200, &status(app)),
        ("POST", ["research", "sessions"]) => post_session(stream, app, &req),
        ("GET", ["research", "sessions"]) => get_sessions(stream, app),
        ("GET", ["research", "sessions", id, "events"]) => get_events(stream, app, id, &req.query),
        ("GET", ["research", "sessions", id, "stream"]) => sse_stream(stream, app, id),
        ("GET", ["research", "sessions", id, "messages"]) => read_jsonish(stream, app, id, "messages"),
        ("GET", ["research", "sessions", id, "pool"]) => get_pool(stream, app, id),
        ("GET", ["research", "sessions", id, "keys"]) => get_keys(stream, app, id),
        ("POST", ["research", "sessions", id, "stop"]) => stop_session(stream, app, id),
        ("GET", ["research", "sessions", id, "files"]) => list_files(stream, app, id, &req.query),
        ("GET", ["research", "sessions", id, "file"]) => read_file(stream, app, id, &req.query),
        ("PUT", ["research", "sessions", id, "file"]) => put_file(stream, app, id, &req),
        ("DELETE", ["research", "sessions", id, "file"]) => delete_file(stream, app, id, &req.query),
        // 第二刀：UI 结构化数据（端点已挂）
        ("GET", ["ui", "tree"]) => ui_tree(stream, app),
        ("POST", ["ui", "action"]) => ui_action(stream, app, &req),
        ("POST", ["ui", "report"]) => ui_report(stream, app, &req),
        // 第三刀：MCP（Streamable HTTP，JSON-RPC 2.0）
        ("POST", ["mcp"]) => mcp_handler(stream, app, &req),
        _ => err_json(stream, 404, &format!("未知端点：{} {}（GET /help 看全部）", req.method, req.path)),
    }
}

fn help_json() -> Value {
    json!({
        "ok": true,
        "name": "qingqian-research-open-api",
        "note": "全部仅监听 127.0.0.1，需要 Bearer 令牌；令牌与端口在科研数据根 research/open_api.json",
        "endpoints": [
            { "method": "POST", "path": "/research/sessions", "body": { "need": "string", "files": [ { "name": "a.pdf", "data": "base64" } ], "sessionId": "可选；不带附件且不传则自动生成" } },
            { "method": "GET", "path": "/research/sessions" },
            { "method": "GET", "path": "/research/sessions/{id}/events", "query": "after=N（跳过前 N 条）" },
            { "method": "GET", "path": "/research/sessions/{id}/stream", "note": "SSE，data 行即 events.jsonl 的每行" },
            { "method": "GET", "path": "/research/sessions/{id}/messages", "note": "OpenAI 格式消息全文（含 image_ref 占位）" },
            { "method": "GET", "path": "/research/sessions/{id}/pool" },
            { "method": "GET", "path": "/research/sessions/{id}/keys" },
            { "method": "POST", "path": "/research/sessions/{id}/stop" },
            { "method": "GET", "path": "/research/sessions/{id}/files", "query": "rel=（工程文件夹相对路径，空=根）" },
            { "method": "GET", "path": "/research/sessions/{id}/file", "query": "rel=（文本 ≤1MB）" },
            { "method": "PUT", "path": "/research/sessions/{id}/file", "body": { "rel": "string", "content": "string" } },
            { "method": "DELETE", "path": "/research/sessions/{id}/file", "query": "rel=" },
            { "method": "GET", "path": "/ui/tree", "note": "主窗口 UI 结构化数据：可交互元素 + ref" },
            { "method": "POST", "path": "/ui/action", "body": { "ref": "u12", "action": "click|fill|read", "value": "fill 时的文本" } },
        ],
    })
}

// ---------- 会话端点 ----------

fn project_root(app: &tauri::AppHandle) -> Result<PathBuf> {
    let store = app.state::<crate::research::config::ResearchStore>();
    Ok(store.data_dir()?.join("project_data"))
}

fn post_session(stream: &mut TcpStream, app: &tauri::AppHandle, req: &Request) -> std::io::Result<()> {
    let body: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => return err_json(stream, 400, &format!("请求体不是合法 JSON：{e}")),
    };
    match start_session_core(app, &body) {
        Ok(v) => reply_json(stream, 200, &v),
        Err(e) => err_json(stream, 400, &e.to_string()),
    }
}

/// 发起会话（REST 与 MCP 工具共用）：附件落盘解析 → chat_core。
/// body: {need, files?:[{name, data(base64)}], sessionId?}
fn start_session_core(app: &tauri::AppHandle, body: &Value) -> Result<Value> {
    let need = body["need"].as_str().unwrap_or("").trim().to_string();
    if need.is_empty() {
        return Err(AppError::Api("need 不能为空".into()));
    }
    // 附件：先落盘解析（与前端 research_upload_file 同一入口），再进对话
    let mut infos: Vec<Value> = Vec::new();
    let root = project_root(app)?;
    let sid_for_upload = body["sessionId"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(session::new_session_id);
    if let Some(files) = body["files"].as_array() {
        for f in files {
            let name = f["name"].as_str().unwrap_or("");
            let data = f["data"].as_str().unwrap_or("");
            if name.is_empty() || data.is_empty() {
                return Err(AppError::Api("files[].name 与 data(base64) 都不能为空".into()));
            }
            let payload = data.split_once("base64,").map(|(_, b)| b.trim()).unwrap_or(data.trim());
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(payload)
                .map_err(|e| AppError::Api(format!("{name} 不是合法 base64：{e}")))?;
            match crate::research::uploads::save_and_parse(&root, &sid_for_upload, name, &bytes) {
                Ok(info) => infos.push(info),
                Err(e) => return Err(AppError::Api(format!("上传 {name} 失败：{e}"))),
            }
        }
    }
    let chat_req = crate::research::cmd::ResearchChatRequest {
        need,
        session_id: body["sessionId"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
            .or(if infos.is_empty() { None } else { Some(sid_for_upload.clone()) }),
        files: infos
            .iter()
            .map(|i| {
                json!({
                    "rel": i["rel"], "kind": i["kind"],
                    "parsedRel": i.get("parsed_rel").cloned().unwrap_or(Value::Null),
                    "chars": i.get("chars").cloned().unwrap_or(json!(0)),
                })
            })
            .collect(),
    };
    // HTTP 会话的丢弃型 Channel：事件持久化在 events.jsonl，客户端经 events/stream 端点取
    let channel = tauri::ipc::Channel::new(|_| Ok(()));
    crate::research::cmd::chat_core(app, chat_req, channel).map(|sid| json!({ "ok": true, "sessionId": sid }))
}

fn get_sessions(stream: &mut TcpStream, app: &tauri::AppHandle) -> std::io::Result<()> {
    let root = match project_root(app) {
        Ok(r) => r,
        Err(e) => return err_json(stream, 500, &e.to_string()),
    };
    match session::list(&root) {
        Ok(list) => reply_json(
            stream,
            200,
            &serde_json::to_value(&list).unwrap_or_default(),
        ),
        Err(e) => err_json(stream, 500, &e.to_string()),
    }
}

fn session_guard(stream: &mut TcpStream, app: &tauri::AppHandle, id: &str) -> std::io::Result<Option<PathBuf>> {
    match session::validate_id(id) {
        Ok(()) => {}
        Err(e) => {
            err_json(stream, 400, &e.to_string())?;
            return Ok(None);
        }
    }
    let root = match project_root(app) {
        Ok(r) => r,
        Err(e) => {
            err_json(stream, 500, &e.to_string())?;
            return Ok(None);
        }
    };
    Ok(Some(root.join(id)))
}

fn get_events(stream: &mut TcpStream, app: &tauri::AppHandle, id: &str, query: &str) -> std::io::Result<()> {
    let root = match project_root(app) {
        Ok(r) => r,
        Err(e) => return err_json(stream, 500, &e.to_string()),
    };
    let after: usize = param(query, "after").and_then(|v| v.parse().ok()).unwrap_or(0);
    match session::get(&root, id) {
        Ok(events) => {
            let total = events.len();
            let slice: Vec<&Value> = events.iter().skip(after).collect();
            let running = app.state::<crate::research::Runtime>().is_running(id);
            reply_json(stream, 200, &json!({ "total": total, "running": running, "events": slice }))
        }
        Err(e) => err_json(stream, 500, &e.to_string()),
    }
}

/// SSE 事件流：每 300ms 轮询 events.jsonl 的增量行推给客户端；断连即退出
fn sse_stream(stream: &mut TcpStream, app: &tauri::AppHandle, id: &str) -> std::io::Result<()> {
    let Some(dir) = session_guard(stream, app, id)? else { return Ok(()) };
    let events_path = dir.join("events.jsonl");
    if stream.set_nonblocking(false).is_err() {
        return Ok(());
    }
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n";
    stream.write_all(head.as_bytes())?;
    let mut sent: usize = 0;
    loop {
        if let Ok(text) = std::fs::read_to_string(&events_path) {
            let lines: Vec<&str> = text.lines().collect();
            while sent < lines.len() {
                let payload = format!("data: {}\n\n", lines[sent]);
                stream.write_all(payload.as_bytes())?;
                stream.flush()?;
                sent += 1;
            }
        }
        // 会话结束且事件不再增长：推一条 running=false 后继续等（客户端自己断开）
        let running = app.state::<crate::research::Runtime>().is_running(id);
        let _ = running;
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}

fn read_jsonish(stream: &mut TcpStream, app: &tauri::AppHandle, id: &str, kind: &str) -> std::io::Result<()> {
    let Some(dir) = session_guard(stream, app, id)? else { return Ok(()) };
    let path = dir.join(format!("{kind}.jsonl"));
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let arr: Vec<Value> = text
                .lines()
                .filter(|l| !l.trim().is_empty())
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect();
            reply_json(stream, 200, &Value::Array(arr))
        }
        Err(_) => err_json(stream, 404, &format!("会话没有 {kind}.jsonl")),
    }
}

fn get_pool(stream: &mut TcpStream, app: &tauri::AppHandle, id: &str) -> std::io::Result<()> {
    let root = match project_root(app) {
        Ok(r) => r,
        Err(e) => return err_json(stream, 500, &e.to_string()),
    };
    match session::read_pool(&root, id) {
        Ok(pool) => reply_json(stream, 200, &pool),
        Err(e) => err_json(stream, 500, &e.to_string()),
    }
}

fn get_keys(stream: &mut TcpStream, app: &tauri::AppHandle, id: &str) -> std::io::Result<()> {
    let root = match project_root(app) {
        Ok(r) => r,
        Err(e) => return err_json(stream, 500, &e.to_string()),
    };
    let keys = session::key_read_all(&root, id);
    reply_json(stream, 200, &serde_json::to_value(&keys).unwrap_or_default())
}

fn stop_session(stream: &mut TcpStream, app: &tauri::AppHandle, id: &str) -> std::io::Result<()> {
    if session::validate_id(id).is_err() {
        return err_json(stream, 400, "会话 id 不合法");
    }
    let rt = app.state::<crate::research::Runtime>();
    rt.stop(id);
    rt.approvals.cancel_session(id);
    reply_json(stream, 200, &json!({ "ok": true }))
}

// ---------- 工程文件端点（完整读写） ----------

fn list_files(stream: &mut TcpStream, app: &tauri::AppHandle, id: &str, query: &str) -> std::io::Result<()> {
    let root = match project_root(app) {
        Ok(r) => r,
        Err(e) => return err_json(stream, 500, &e.to_string()),
    };
    let rel = param(query, "rel").unwrap_or_default();
    match crate::research::fsops::list_dir(&root, id, &rel) {
        Ok(entries) => reply_json(stream, 200, &serde_json::to_value(&entries).unwrap_or_default()),
        Err(e) => err_json(stream, 400, &e.to_string()),
    }
}

fn read_file(stream: &mut TcpStream, app: &tauri::AppHandle, id: &str, query: &str) -> std::io::Result<()> {
    let root = match project_root(app) {
        Ok(r) => r,
        Err(e) => return err_json(stream, 500, &e.to_string()),
    };
    let rel = param(query, "rel").unwrap_or_default();
    match crate::research::fsops::read_file(&root, id, &rel) {
        Ok(v) => reply_json(stream, 200, &v),
        Err(e) => err_json(stream, 400, &e.to_string()),
    }
}

fn put_file(stream: &mut TcpStream, app: &tauri::AppHandle, id: &str, req: &Request) -> std::io::Result<()> {
    let body: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => return err_json(stream, 400, &format!("请求体不是合法 JSON：{e}")),
    };
    let root = match project_root(app) {
        Ok(r) => r,
        Err(e) => return err_json(stream, 500, &e.to_string()),
    };
    let rel = body["rel"].as_str().unwrap_or("");
    let content = body["content"].as_str().unwrap_or("");
    match crate::research::fsops::write_file(&root, id, rel, content) {
        Ok(v) => reply_json(stream, 200, &v),
        Err(e) => err_json(stream, 400, &e.to_string()),
    }
}

fn delete_file(stream: &mut TcpStream, app: &tauri::AppHandle, id: &str, query: &str) -> std::io::Result<()> {
    let root = match project_root(app) {
        Ok(r) => r,
        Err(e) => return err_json(stream, 500, &e.to_string()),
    };
    let rel = param(query, "rel").unwrap_or_default();
    match crate::research::fsops::delete_file(&root, id, &rel) {
        Ok(()) => reply_json(stream, 200, &json!({ "ok": true })),
        Err(e) => err_json(stream, 400, &e.to_string()),
    }
}

// ---------- 第二刀：UI 结构化数据（端点已挂，实现见 ui_tree/ui_action/ui_report） ----------

/// 一次 UI 采集的回调登记：/ui/tree 发脚本进主窗口 webview，
/// 注入的 JS 把结果 POST 回 /ui/report，这里按 id 配对唤醒等待方。
static UI_HUB: OnceLock<std::sync::Mutex<std::collections::HashMap<String, tokio::sync::oneshot::Sender<Value>>>> =
    OnceLock::new();

fn ui_hub() -> &'static std::sync::Mutex<std::collections::HashMap<String, tokio::sync::oneshot::Sender<Value>>> {
    UI_HUB.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn ui_tree(stream: &mut TcpStream, app: &tauri::AppHandle) -> std::io::Result<()> {
    // 给主窗口 webview 注入采集脚本：枚举可交互元素（按钮/输入/链接/文本）并打 ref，
    // 结果 POST 回 /ui/report。结构化数据让 AI 不截图即可掌控 UI 布局与操作。
    let Some(win) = app.get_webview_window("main") else {
        return err_json(stream, 409, "主窗口不存在（可能处于守护模式）");
    };
    let req_id = new_ui_id("ui");
    let port = match PORT.get() {
        Some(p) => *p,
        None => return err_json(stream, 409, "开放接口未启动"),
    };
    let Ok(token) = load_or_create_token(app) else {
        return err_json(stream, 500, "读取接入令牌失败");
    };
    let script = ui_collect_script(&token, &req_id, port);
    if win.eval(&script).is_err() {
        return err_json(stream, 500, "向主窗口注入采集脚本失败");
    }
    let result = wait_ui_report(&req_id);
    reply_json(stream, 200, &result)
}

fn new_ui_id(prefix: &str) -> String {
    format!(
        "{}-{}-{}",
        prefix,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0),
        std::process::id()
    )
}

/// 注入主窗口的 DOM 采集脚本：枚举可交互元素，编号 ref，带令牌 POST 回 /ui/report。
/// 与 site_detect 的 ref 打标同一思想，但目标是青签自己的 UI。
/// 全部用字符串拼接组装（脚本里花括号太多，format! 会把转义搞乱）。
fn ui_collect_script(token: &str, req_id: &str, port: u16) -> String {
    let id_json = serde_json::to_string(req_id).unwrap_or_default();
    let mut s = String::new();
    s.push_str("(function(){\n");
    s.push_str("  const out = [];\n");
    s.push_str("  const els = document.querySelectorAll('button, a, input, textarea, select, [role=\"button\"], [contenteditable=\"true\"]');\n");
    s.push_str("  let n = 0;\n");
    s.push_str("  for (const el of els) {\n");
    s.push_str("    if (n >= 300) break;\n");
    s.push_str("    const r = el.getBoundingClientRect();\n");
    s.push_str("    if (r.width === 0 && r.height === 0) continue;\n");
    s.push_str("    const style = getComputedStyle(el);\n");
    s.push_str("    if (style.visibility === 'hidden' || style.display === 'none') continue;\n");
    s.push_str("    const ref = 'u' + (n++);\n");
    s.push_str("    el.setAttribute('data-ui-ref', ref);\n");
    s.push_str("    out.push({\n");
    s.push_str("      ref: ref,\n");
    s.push_str("      tag: el.tagName.toLowerCase(),\n");
    s.push_str("      text: (el.innerText || el.value || el.placeholder || el.getAttribute('aria-label') || '').trim().slice(0, 80),\n");
    s.push_str("      value: (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT') ? String(el.value ?? '').slice(0, 80) : undefined,\n");
    s.push_str("      rect: { x: Math.round(r.x), y: Math.round(r.y), w: Math.round(r.width), h: Math.round(r.height) },\n");
    s.push_str("      disabled: !!el.disabled,\n");
    s.push_str("    });\n");
    s.push_str("  }\n");
    s.push_str(&format!(
        "  const body = JSON.stringify({{ id: {id_json}, ok: true, title: document.title, elements: out }});\n"
    ));
    s.push_str(&format!(
        "  fetch('http://127.0.0.1:{port}/ui/report', {{ method: 'POST', body: body, headers: {{ 'Authorization': 'Bearer {token}' }} }}).catch(function(){{}});\n"
    ));
    s.push_str("})();\n");
    s
}

/// 等 /ui/report 的回传：最多 3 秒，超时如实报错
fn wait_ui_report(req_id: &str) -> Value {
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    ui_hub().lock().unwrap().insert(req_id.to_string(), tx);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match rx.try_recv() {
            Ok(v) => return v,
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                return json!({ "ok": false, "error": "UI 采集通道关闭" });
            }
            Err(_) => {
                if std::time::Instant::now() >= deadline {
                    ui_hub().lock().unwrap().remove(req_id);
                    return json!({ "ok": false, "error": "UI 采集超时（3s）" });
                }
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
        }
    }
}

/// 采集脚本回传：按 id 配对唤醒 /ui/tree 的等待方
fn ui_report(stream: &mut TcpStream, _app: &tauri::AppHandle, req: &Request) -> std::io::Result<()> {
    let body: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => return err_json(stream, 400, &format!("report 不是合法 JSON：{e}")),
    };
    let id = body["id"].as_str().unwrap_or("").to_string();
    let tx = ui_hub().lock().unwrap().remove(&id);
    if let Some(tx) = tx {
        let _ = tx.send(body);
    }
    reply_json(stream, 200, &json!({ "ok": true }))
}

/// 按 ref 操作 UI：click（元素点击）/ fill（输入文本，textarea/input）/ read（读当前值）。
/// ref 由上一次 /ui/tree 给出；页面变化后必须重新采集。
fn ui_action(stream: &mut TcpStream, app: &tauri::AppHandle, req: &Request) -> std::io::Result<()> {
    let body: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => return err_json(stream, 400, &format!("请求体不是合法 JSON：{e}")),
    };
    match ui_action_core(app, &body) {
        Ok(v) => reply_json(stream, 200, &v),
        Err(e) => err_json(stream, 400, &e.to_string()),
    }
}

fn ui_action_core(app: &tauri::AppHandle, body: &Value) -> Result<Value> {
    let Some(win) = app.get_webview_window("main") else {
        return Err(AppError::Api("主窗口不存在".into()));
    };
    let port = PORT.get().copied().ok_or_else(|| AppError::Api("开放接口未启动".into()))?;
    let token = load_or_create_token(app)?;
    let rref = body["ref"].as_str().unwrap_or("").trim().to_string();
    if rref.is_empty() || !rref.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(AppError::Api("ref 不合法（由 /ui/tree 给出）".into()));
    }
    let action = body["action"].as_str().unwrap_or("click").trim().to_string();
    if !["click", "fill", "read"].contains(&action.as_str()) {
        return Err(AppError::Api("action 只支持 click / fill / read".into()));
    }
    let value = body["value"].as_str().unwrap_or("").to_string();
    let req_id = new_ui_id("ua");
    let id_json = serde_json::to_string(&req_id).unwrap_or_default();
    let js_value = serde_json::to_string(&value).unwrap_or_default();
    // 一次 eval 完成：按 ref 找元素 → 执行动作 → 带令牌 POST 回 /ui/report
    let mut s = String::new();
    s.push_str("(function(){\n");
    s.push_str(&format!("  const el = document.querySelector('[data-ui-ref=\"{rref}\"]');\n"));
    s.push_str(&format!(
        "  const post = function(r){{ fetch('http://127.0.0.1:{port}/ui/report', {{ method:'POST', body: JSON.stringify(Object.assign({{ id: {id_json} }}, r)), headers: {{ 'Authorization': 'Bearer {token}' }} }}).catch(function(){{}}); }};\n"
    ));
    s.push_str("  if (!el) { post({ ok:false, error:'ref 不存在（页面变化后请重新 /ui/tree）' }); return; }\n");
    s.push_str("  try {\n");
    s.push_str(&format!("    if ('{action}' === 'click') {{ el.click(); post({{ ok:true, acted:'click' }}); }}\n"));
    s.push_str(&format!("    else if ('{action}' === 'fill') {{\n"));
    s.push_str("      el.focus();\n");
    s.push_str("      if ('value' in el) {\n");
    s.push_str(&format!("        el.value = {js_value};\n"));
    s.push_str("        el.dispatchEvent(new Event('input', { bubbles:true }));\n");
    s.push_str("        el.dispatchEvent(new Event('change', { bubbles:true }));\n");
    s.push_str("      } else { el.textContent = ");
    s.push_str(&js_value);
    s.push_str("; }\n");
    s.push_str("      post({ ok:true, acted:'fill' });\n");
    s.push_str("    }\n");
    s.push_str(&format!("    else if ('{action}' === 'read') {{ post({{ ok:true, value: String(el.value ?? el.innerText ?? '') }}); }}\n"));
    s.push_str("    else { post({ ok:false, error:'未知动作' }); }\n");
    s.push_str("  } catch (e) { post({ ok:false, error: String(e) }); }\n");
    s.push_str("})();\n");
    if win.eval(&s).is_err() {
        return Err(AppError::Api("注入动作脚本失败".into()));
    }
    Ok(wait_ui_report(&req_id))
}

// ---------- 第三刀：MCP（Streamable HTTP，JSON-RPC 2.0） ----------

/// MCP 入口：initialize / tools/list / tools/call / ping。
/// 通知（无 id）按 202 空回包；工具调用与 REST 端点共用同一批内部函数。
fn mcp_handler(stream: &mut TcpStream, app: &tauri::AppHandle, req: &Request) -> std::io::Result<()> {
    let body: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => return err_json(stream, 400, &format!("MCP 请求不是合法 JSON：{e}")),
    };
    let id = body["id"].clone();
    if id.is_null() {
        // notification（initialized / cancelled 等）：无回包内容
        return reply(stream, 202, "application/json", "");
    }
    let method = body["method"].as_str().unwrap_or("");
    let result = match method {
        "initialize" => json!({
            "protocolVersion": "2025-06-18",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "qingqian-research", "version": env!("CARGO_PKG_VERSION") },
        }),
        "ping" => json!({}),
        "tools/list" => mcp_tools_json(),
        "tools/call" => match mcp_call(app, &body["params"]) {
            Ok(v) => v,
            Err(e) => {
                return reply_json(
                    stream,
                    200,
                    &json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": e.to_string() } }),
                );
            }
        },
        other => {
            return reply_json(
                stream,
                200,
                &json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("未知方法：{other}") } }),
            );
        }
    };
    reply_json(stream, 200, &json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn tool_def(name: &str, desc: &str, schema: Value) -> Value {
    json!({ "name": name, "description": desc, "inputSchema": schema })
}

fn mcp_tools_json() -> Value {
    json!({ "tools": [
        tool_def("research_start_chat", "发起一次科研会话（续聊传 sessionId）；files 可带附件（base64），返回 sessionId，事件经 research_get_events 轮询",
            json!({ "type": "object", "properties": {
                "need": { "type": "string", "description": "研究需求文本" },
                "sessionId": { "type": "string", "description": "可选：续聊已有会话" },
                "files": { "type": "array", "items": { "type": "object", "properties": {
                    "name": { "type": "string" }, "data": { "type": "string", "description": "base64（可带 data: 前缀）" } }, "required": ["name", "data"] } },
            }, "required": ["need"] })),
        tool_def("research_get_events", "读取会话事件（含 running 标记）：工具调用、笔记、收工摘要都在里面",
            json!({ "type": "object", "properties": {
                "sessionId": { "type": "string" },
                "after": { "type": "integer", "description": "跳过前 N 条（轮询增量用）" },
            }, "required": ["sessionId"] })),
        tool_def("research_stop", "停止一个正在运行的科研会话",
            json!({ "type": "object", "properties": { "sessionId": { "type": "string" } }, "required": ["sessionId"] })),
        tool_def("research_list_sessions", "列出全部科研会话（按更新时间倒序）", json!({ "type": "object", "properties": {} })),
        tool_def("research_get_messages", "读取会话的 OpenAI 格式消息全文（图片是 image_ref 占位）",
            json!({ "type": "object", "properties": { "sessionId": { "type": "string" } }, "required": ["sessionId"] })),
        tool_def("research_get_pool", "读取会话文献池快照",
            json!({ "type": "object", "properties": { "sessionId": { "type": "string" } }, "required": ["sessionId"] })),
        tool_def("research_get_keys", "读取会话持久笔记（研究设计/假设/结论/对比表/缺口/灵感）",
            json!({ "type": "object", "properties": { "sessionId": { "type": "string" } }, "required": ["sessionId"] })),
        tool_def("research_list_files", "列会话工程文件夹目录（rel 为相对路径，空=根）",
            json!({ "type": "object", "properties": { "sessionId": { "type": "string" }, "rel": { "type": "string" } }, "required": ["sessionId"] })),
        tool_def("research_read_file", "读会话工程文件夹里的文本文件（≤1MB）",
            json!({ "type": "object", "properties": { "sessionId": { "type": "string" }, "rel": { "type": "string" } }, "required": ["sessionId", "rel"] })),
        tool_def("research_write_file", "写会话工程文件夹里的文本文件（父目录自动创建）",
            json!({ "type": "object", "properties": { "sessionId": { "type": "string" }, "rel": { "type": "string" }, "content": { "type": "string" } }, "required": ["sessionId", "rel", "content"] })),
        tool_def("research_ui_tree", "采集青签主窗口 UI 的结构化数据：可交互元素 + ref + 坐标，AI 无需截图即可掌控布局",
            json!({ "type": "object", "properties": {} })),
        tool_def("research_ui_action", "按 ref 操作 UI：click 点击 / fill 输入 / read 读值。页面变化后必须重新 research_ui_tree",
            json!({ "type": "object", "properties": {
                "ref": { "type": "string" },
                "action": { "type": "string", "enum": ["click", "fill", "read"] },
                "value": { "type": "string", "description": "fill 时的输入文本" },
            }, "required": ["ref", "action"] })),
    ] })
}

/// tools/call 分发：参数即 REST 端点的 body，返回值统一包成 MCP content 文本
fn mcp_call(app: &tauri::AppHandle, params: &Value) -> Result<Value> {
    let name = params["name"].as_str().unwrap_or("");
    let args = params["arguments"].clone();
    let raw = match name {
        "research_start_chat" => start_session_core(app, &args)?,
        "research_stop" => {
            let sid = args["sessionId"].as_str().unwrap_or("");
            let rt = app.state::<crate::research::Runtime>();
            rt.stop(sid);
            rt.approvals.cancel_session(sid);
            json!({ "ok": true })
        }
        "research_list_sessions" => {
            let root = project_root(app)?;
            serde_json::to_value(session::list(&root)).unwrap_or_default()
        }
        "research_get_events" => {
            let sid = args["sessionId"].as_str().unwrap_or("");
            let root = project_root(app)?;
            let events = session::get(&root, sid)?;
            let after = args["after"].as_u64().unwrap_or(0) as usize;
            let running = app.state::<crate::research::Runtime>().is_running(sid);
            json!({ "total": events.len(), "running": running,
                    "events": events.into_iter().skip(after).collect::<Vec<_>>() })
        }
        "research_get_messages" => {
            let sid = args["sessionId"].as_str().unwrap_or("");
            let root = project_root(app)?;
            Value::Array(session::read_messages(&root, sid)?)
        }
        "research_get_pool" => {
            let sid = args["sessionId"].as_str().unwrap_or("");
            let root = project_root(app)?;
            session::read_pool(&root, sid)?
        }
        "research_get_keys" => {
            let sid = args["sessionId"].as_str().unwrap_or("");
            let root = project_root(app)?;
            serde_json::to_value(session::key_read_all(&root, sid)).unwrap_or_default()
        }
        "research_list_files" => {
            let sid = args["sessionId"].as_str().unwrap_or("");
            let root = project_root(app)?;
            let rel = args["rel"].as_str().unwrap_or("");
            serde_json::to_value(crate::research::fsops::list_dir(&root, sid, rel)?).unwrap_or_default()
        }
        "research_read_file" => {
            let sid = args["sessionId"].as_str().unwrap_or("");
            let root = project_root(app)?;
            crate::research::fsops::read_file(&root, sid, args["rel"].as_str().unwrap_or(""))?
        }
        "research_write_file" => {
            let sid = args["sessionId"].as_str().unwrap_or("");
            let root = project_root(app)?;
            crate::research::fsops::write_file(
                &root, sid,
                args["rel"].as_str().unwrap_or(""),
                args["content"].as_str().unwrap_or(""),
            )?
        }
        "research_ui_tree" => ui_tree_value(app)?,
        "research_ui_action" => ui_action_core(app, &args)?,
        other => return Err(AppError::Api(format!("未知工具：{other}"))),
    };
    Ok(json!({ "content": [{ "type": "text", "text": raw.to_string() }] }))
}

/// /ui/tree 的无流版本（MCP 工具用）：注入采集脚本并等回执
fn ui_tree_value(app: &tauri::AppHandle) -> Result<Value> {
    let Some(win) = app.get_webview_window("main") else {
        return Err(AppError::Api("主窗口不存在".into()));
    };
    let port = PORT.get().copied().ok_or_else(|| AppError::Api("开放接口未启动".into()))?;
    let token = load_or_create_token(app)?;
    let req_id = new_ui_id("ui");
    let script = ui_collect_script(&token, &req_id, port);
    if win.eval(&script).is_err() {
        return Err(AppError::Api("向主窗口注入采集脚本失败".into()));
    }
    Ok(wait_ui_report(&req_id))
}
