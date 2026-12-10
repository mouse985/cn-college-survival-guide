//! 智能体工具的执行宿主（Android `:agent` 一次性进程）
//!
//! 形态：`:core` 写一条请求 → 拉起 `:agent` → `:agent` 只执行这一个工具、
//! 写回结果、记一行日志、`stopSelf()`。下次调用再冷启动。
//!
//! 为什么要拆：Python 沙箱与 WebView 渲染都曾把整个进程 abort 掉（TLS key 耗尽、
//! 栈溢出）。放在 `:core` 里，一次工具崩溃就会带着队列一起消失；放在这里，
//! 最坏只是这一次工具调用失败，逐题进度和快照都还在。

use crate::error::{AppError, Result};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// 一次工具调用的总超时
///
/// 必须比 `run_python` 自己的硬超时更长（默认 90s、上限 120s）：
/// 早先这里是 60s，和 Python 的 60s 撞在一起，结果是 `:core` 先超时、
/// 拿到「工具进程无响应」，脚本重启前存好的图和 stdout 全部丢失。
/// 这里只兜「进程被杀/没写回执」，让工具自己的超时先说话。
const CALL_TIMEOUT: Duration = Duration::from_secs(150);
/// 结果轮询间隔：文件就绪即返回，不用等满
const POLL: Duration = Duration::from_millis(50);

/// 请求序号：同一毫秒内多次调用也不能撞文件名
static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn request_id() -> String {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{millis}-{seq}")
}

/// 工具邮箱：`<题目的父目录>/.mailbox/q-<qid>`
///
/// 必须放在题目目录**之外**。早先它是 `<题目目录>/inbox`，模型 `os.listdir('.')`
/// 一眼就看见 `inbox/req-*.json`，连着 5 轮去 open / os.walk 读自己的请求体
/// （2026-11-13 贪心那道题就是这么把 9 轮烧完、一次 code_shot 都没调到的）。
/// 邮箱属于宿主内部协议，不该出现在模型的工作区里。
fn mailbox_dir(task_dir: &Path) -> PathBuf {
    let name = task_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "q-unknown".to_string());
    task_dir
        .parent()
        .unwrap_or(task_dir)
        .join(".mailbox")
        .join(name)
}

/// `:core` 侧：写请求 → 拉起 `:agent` → 等结果
pub async fn call_tool(dir: &Path, op: &str, args: Value) -> Result<String> {
    let inbox = mailbox_dir(dir);
    std::fs::create_dir_all(&inbox)
        .map_err(|e| AppError::Store(format!("创建工具邮箱失败: {e}")))?;

    let id = request_id();
    let request_path = inbox.join(format!("req-{id}.json"));
    let tmp = inbox.join(format!("req-{id}.json.tmp"));
    let body = json!({ "id": id, "op": op, "args": args }).to_string();
    std::fs::write(&tmp, body).map_err(|e| AppError::Store(format!("写工具请求失败: {e}")))?;
    // 原子交接：`:agent` 只会在 rename 之后看到完整文件
    std::fs::rename(&tmp, &request_path)
        .map_err(|e| AppError::Store(format!("投递工具请求失败: {e}")))?;

    if let Err(e) = crate::core::launch_tool_process(request_path.to_string_lossy().as_ref()) {
        let _ = std::fs::remove_file(&request_path);
        return Err(e);
    }

    let result_path = inbox.join(format!("res-{id}.json"));
    let deadline = Instant::now() + CALL_TIMEOUT;
    loop {
        if let Ok(text) = std::fs::read_to_string(&result_path) {
            let _ = std::fs::remove_file(&result_path);
            let _ = std::fs::remove_file(&request_path);
            let value: Value = serde_json::from_str(&text)
                .map_err(|e| AppError::Api(format!("工具回执不是 JSON: {e}")))?;
            if value.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                return Ok(value
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string());
            }
            let reason = value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("工具进程没有说明原因");
            return Err(AppError::Api(reason.to_string()));
        }
        if Instant::now() >= deadline {
            let _ = std::fs::remove_file(&request_path);
            // 兜底：脚本死循环时 `:agent` 可能连回执都写不出来。
            // 不在这里停掉它，后续所有工具调用都会继续等同一个死进程。
            #[cfg(target_os = "android")]
            let _ = crate::core::stop_tool_process();
            return Err(AppError::Api(format!(
                "工具进程无响应（{}s 超时）",
                CALL_TIMEOUT.as_secs()
            )));
        }
        tokio::time::sleep(POLL).await;
    }
}

// ---------------------------------------------------------------------------
// JNI 入口（`:agent` 进程）
// ---------------------------------------------------------------------------

#[cfg(target_os = "android")]
fn java_string(env: &mut jni::JNIEnv, value: &jni::objects::JString) -> Option<String> {
    env.get_string(value).ok().map(Into::into)
}

/// `AgentBridge.nativeInitAgent(logDir): Boolean`
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_qingqian_app_AgentBridge_nativeInitAgent(
    mut env: jni::JNIEnv,
    _class: jni::objects::JClass,
    log_dir: jni::objects::JString,
) -> jni::sys::jboolean {
    let Some(dir) = java_string(&mut env, &log_dir) else {
        return jni::sys::JNI_FALSE;
    };
    match crate::diag::init(Path::new(&dir)) {
        Ok(()) => jni::sys::JNI_TRUE,
        Err(e) => {
            // 日志起不来就没法留现场，但工具本身还能跑：只报错不退出
            eprintln!("agent diag init failed: {e}");
            jni::sys::JNI_FALSE
        }
    }
}

/// `AgentBridge.nativeLog(message)`
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_qingqian_app_AgentBridge_nativeLog(
    mut env: jni::JNIEnv,
    _class: jni::objects::JClass,
    message: jni::objects::JString,
) {
    if let Some(text) = java_string(&mut env, &message) {
        crate::diag::log("agent", &text);
    }
}

/// `AgentBridge.nativeRunTool(requestPath): String`
///
/// 返回回执 JSON（`{ok, content, error}`），由 Kotlin 写盘。
/// 这里只处理不需要 UI 线程的工具；HTML→PNG 由 Kotlin 侧用 WebView 做。
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_qingqian_app_AgentBridge_nativeRunTool(
    mut env: jni::JNIEnv,
    _class: jni::objects::JClass,
    request_path: jni::objects::JString,
) -> jni::sys::jstring {
    // 缓存 JavaVM，供 run_python 反向调用 Kotlin 的 PyRuntime 使用
    crate::runtime::android::init(&mut env);
    let body = match java_string(&mut env, &request_path) {
        Some(path) => run_request(Path::new(&path)),
        None => failure("工具请求路径为空"),
    };
    // 回给 Kotlin 的字符串所有权交给 JVM，这里返回裸指针
    match env.new_string(body) {
        Ok(text) => text.into_raw(),
        Err(e) => {
            eprintln!("nativeRunTool: new_string failed: {e}");
            std::ptr::null_mut()
        }
    }
}

/// 执行一条请求，返回回执 JSON 文本
#[cfg(target_os = "android")]
fn run_request(path: &Path) -> String {
    let started = Instant::now();
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => return failure(&format!("读取工具请求失败: {e}")),
    };
    let request: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(e) => return failure(&format!("工具请求不是 JSON: {e}")),
    };
    let op = request.get("op").and_then(Value::as_str).unwrap_or("");
    let args = request.get("args").cloned().unwrap_or_else(|| json!({}));

    let result = match op {
        "markdown_to_docx" => run_docx(&args),
        "run_python" => run_python(&args),
        other => Err(AppError::Api(format!("工具进程不支持 {other}"))),
    };

    let elapsed = started.elapsed().as_millis();
    match result {
        Ok(content) => {
            crate::diag::log("agent", &format!("op={op} 耗时={elapsed}ms ok=true"));
            json!({ "ok": true, "content": content, "error": Value::Null }).to_string()
        }
        Err(e) => {
            crate::diag::log(
                "agent",
                &format!("op={op} 耗时={elapsed}ms ok=false error={e}"),
            );
            failure(&e.to_string())
        }
    }
}

#[cfg(target_os = "android")]
fn run_docx(args: &Value) -> Result<String> {
    let markdown = args.get("markdown").and_then(Value::as_str).unwrap_or("");
    if markdown.trim().is_empty() {
        return Err(AppError::Api("markdown_to_docx 缺少 markdown 参数".into()));
    }
    let out = args
        .get("out")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| AppError::Api("markdown_to_docx 缺少输出路径".into()))?;
    let out = Path::new(out);
    // 相对图片路径以产物目录为基准：图片也在同一个任务目录里
    let base = out.parent();
    let report = crate::tools::document::markdown_to_docx(markdown, base, out)?;
    Ok(json!({
        "ok": true,
        "file": report.path,
        "bytes": report.bytes,
        "paragraphs": report.paragraphs,
        "images": report.images,
    })
    .to_string())
}

/// `run_python`：交给同进程的 Chaquopy 执行。
///
/// `out_dir` 由 `:core` 的 `with_output` 补上，就是本题的私有根目录；
/// 这里不做路径拼装，只校验它存在。
#[cfg(target_os = "android")]
fn run_python(args: &Value) -> Result<String> {
    let out = args
        .get("out_dir")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| AppError::Api("run_python 缺少 out_dir 参数".into()))?;
    let dir = Path::new(out);
    if !dir.is_dir() {
        return Err(AppError::Api(format!(
            "run_python 的题目目录不存在: {}",
            dir.display()
        )));
    }
    crate::runtime::run(args, dir)
}

#[cfg(target_os = "android")]
fn failure(message: &str) -> String {
    json!({ "ok": false, "content": Value::Null, "error": message }).to_string()
}
