//! 主控手眼（第一期）：不导航、原地进入任意 iframe 执行脚本。
//!
//! 旧路（`cmd_rencaiya` 的 `inner_frame_hint`）只会"找到内层框架的 URL，
//! 然后把整个标签导航过去"。这对外壳页可以直接打开的站点成立；框架需要
//! 外层会话、postMessage 撑场时，导航过去就是一片空白。
//!
//! 这里改成 **进程内原生 CDP**（与 `capture.rs` 同款机制：
//! `CallDevToolsProtocolMethod` + `GetDevToolsProtocolEventReceiver`）：
//!
//! 1. `Runtime.enable` 后订阅 `executionContextCreated`，收集每个执行
//!    上下文归属哪个框架（事件的 `auxData.frameId`）；
//! 2. `Page.getFrameTree` 拿 frameId → URL 映射，按 URL 挑目标框架；
//! 3. `Runtime.evaluate` 带 `contextId` 执行——CDP 是宿主特权，**跨域
//!    iframe 的上下文一样进**，不受页面同源策略限制，页面毫无感知。
//!
//! 不开放调试端口、不引新依赖、不影响正常浏览；唯一的代价是每次调用
//! 要装一个事件接收器（mem::forget 保活，`capture.rs` 的既有先例，量级
//! 可忽略）。
//!
//! 只读原则不变：本模块只提供"在指定框架里执行一段脚本"的原语，做什么
//! （普查 / 深挖 / 回读）由调用方决定。框架树递归展平，嵌套框架一并覆盖。
//!
//! # 与 page_eval 的返回约定
//!
//! 返回值与 [`super::page::page_eval`] 完全一致：JS 返回值序列化成的
//! JSON 字符串（调用方再 parse 一次得内容）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::error::{AppError, Result};

#[cfg(target_os = "windows")]
use tauri::AppHandle;

/// 执行上下文最长等多久（Runtime.enable 之后既有上下文的事件很快到，
/// 但框架自己是懒加载时可能要等页面刷新）
const CTX_WAIT: Duration = Duration::from_secs(3);

/// URL 是否命中匹配串（大小写不敏感；空串命中任意框架）
#[cfg(any(target_os = "windows", test))]
fn src_matches(source: &str, pattern: &str) -> bool {
    source.to_lowercase().contains(&pattern.to_lowercase())
}

// ---------------- 纯函数（可单测） ----------------

/// 递归展平 Page.getFrameTree 的响应 → (frameId, url) 列表，按树序
#[cfg(any(target_os = "windows", test))]
fn flatten_frame_tree(root: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    walk(root, &mut out);
    fn walk(node: &Value, out: &mut Vec<(String, String)>) {
        let frame = &node["frame"];
        let id = frame["frameId"].as_str().unwrap_or("").to_string();
        if !id.is_empty() {
            let url = frame["url"].as_str().unwrap_or("").to_string();
            out.push((id, url));
        }
        if let Some(children) = node["childFrames"].as_array() {
            for c in children {
                walk(c, out);
            }
        }
    }
    out
}

/// 在框架树里挑出 URL 命中 `pattern` 的框架，并从执行上下文表里找它的
/// contextId。返回 (contextId, url)。多框架命中时按树序取第一个"已有
/// 执行上下文"的——懒加载框架没有上下文，跳过去试下一个。
#[cfg(any(target_os = "windows", test))]
fn pick_context(
    ctxs: &HashMap<i64, String>,
    tree: &[(String, String)],
    pattern: &str,
) -> Option<(i64, String)> {
    for (frame_id, url) in tree {
        if !src_matches(url, pattern) {
            continue;
        }
        for (ctx_id, ctx_frame) in ctxs {
            if ctx_frame == frame_id {
                return Some((*ctx_id, url.clone()));
            }
        }
    }
    None
}

/// 解析 Runtime.evaluate 的 CDP 响应 → 与 page_eval 同形状的 JSON 字符串。
/// 三层：响应级 error、页面级异常 exceptionDetails、正常 result.result.value。
#[cfg(any(target_os = "windows", test))]
fn parse_eval_response(resp: &str) -> std::result::Result<String, String> {
    let v: Value = serde_json::from_str(resp)
        .map_err(|e| format!("CDP 响应不是合法 JSON：{e} · {resp}"))?;
    if let Some(msg) = v["error"]["message"].as_str() {
        return Err(format!("CDP 调用被拒：{msg}"));
    }
    if let Some(exc) = v["result"]["exceptionDetails"].as_object() {
        let text = exc["exception"]["description"]
            .as_str()
            .or_else(|| exc["text"].as_str())
            .unwrap_or("未知页面异常");
        return Err(format!("页面脚本抛异常：{text}"));
    }
    let value = &v["result"]["result"]["value"];
    if value.is_null() && !v["result"]["result"]["type"].as_str().is_some_and(|t| t == "object") {
        // undefined / null 原样带回字面量，与 ExecuteScript 的 "undefined" 约定一致
        return Ok("undefined".into());
    }
    serde_json::to_string(value).map_err(|e| format!("结果序列化失败：{e}"))
}

// ---------------- COM 调用（windows） ----------------

#[cfg(target_os = "windows")]
mod win {
    use super::*;
    use tauri::webview::PlatformWebview;
    use tauri::{AppHandle, Manager};
    use webview2_com::{
        take_pwstr, CallDevToolsProtocolMethodCompletedHandler,
        DevToolsProtocolEventReceivedEventHandler,
    };
    use windows::core::{HSTRING, PWSTR};

    /// 在主线程发起一次 CDP 方法调用并等结果（10s 超时）。
    /// 返回响应 JSON 字符串。
    pub(super) fn cdp_call(
        app: &AppHandle,
        label: &str,
        method: &str,
        params: &str,
    ) -> Result<String> {
        let webview = app
            .get_webview(label)
            .ok_or_else(|| AppError::Platform("网页窗口未打开".into()))?;

        let (result_tx, result_rx) =
            std::sync::mpsc::channel::<std::result::Result<String, String>>();
        let (start_tx, start_rx) = std::sync::mpsc::channel::<std::result::Result<(), String>>();
        let method = method.to_string();
        let params = params.to_string();

        webview
            .with_webview(move |wv: PlatformWebview| {
                let started = (|| -> std::result::Result<(), String> {
                    let core =
                        unsafe { wv.controller().CoreWebView2() }.map_err(|e| e.to_string())?;
                    let sender = result_tx.clone();
                    let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                        move |hr, resp: String| {
                            let out = match hr {
                                Ok(()) => Ok(resp),
                                Err(e) => Err(format!("CDP 调用失败：{e}")),
                            };
                            let _ = sender.send(out);
                            Ok(())
                        },
                    ));
                    unsafe {
                        core.CallDevToolsProtocolMethod(
                            &HSTRING::from(method.as_str()),
                            &HSTRING::from(params.as_str()),
                            &handler,
                        )
                    }
                    .map_err(|e| e.to_string())
                })();
                let _ = start_tx.send(started);
            })
            .map_err(|e| AppError::Platform(format!("网页窗口不可用: {e}")))?;

        start_rx
            .recv()
            .map_err(|_| AppError::Platform("CDP 调用没能发起".into()))?
            .map_err(AppError::Platform)?;

        result_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| AppError::Platform("CDP 调用响应超时".into()))?
            .map_err(AppError::Platform)
    }

    /// 装 Runtime.executionContextCreated 收集器并 Runtime.enable。
    /// 返回 (ctxId → frameId) 共享表；事件接收器 mem::forget 保活
    /// （capture.rs 先例：windows-rs 的 COM 接口不实现 Send，无法托管释放）。
    pub(super) fn collect_contexts(
        app: &AppHandle,
        label: &str,
    ) -> Result<Arc<Mutex<HashMap<i64, String>>>> {
        let webview = app
            .get_webview(label)
            .ok_or_else(|| AppError::Platform("网页窗口未打开".into()))?;

        let map: Arc<Mutex<HashMap<i64, String>>> = Arc::default();
        let (start_tx, start_rx) = std::sync::mpsc::channel::<std::result::Result<(), String>>();
        let map_for_handler = map.clone();

        webview
            .with_webview(move |wv: PlatformWebview| {
                let started = (|| -> std::result::Result<(), String> {
                    let core =
                        unsafe { wv.controller().CoreWebView2() }.map_err(|e| e.to_string())?;

                    let recv = unsafe {
                        core.GetDevToolsProtocolEventReceiver(&HSTRING::from(
                            "Runtime.executionContextCreated",
                        ))
                    }
                    .map_err(|e| e.to_string())?;
                    let h = DevToolsProtocolEventReceivedEventHandler::create(Box::new(
                        move |_sender, args| {
                            let Some(args) = args else { return Ok(()) };
                            let mut p = PWSTR::null();
                            if unsafe { args.ParameterObjectAsJson(&mut p) }.is_ok() {
                                let text = take_pwstr(p);
                                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                                    let id = v["context"]["id"].as_i64().unwrap_or(0);
                                    let fid = v["context"]["auxData"]["frameId"]
                                        .as_str()
                                        .unwrap_or("")
                                        .to_string();
                                    if id != 0 && !fid.is_empty() {
                                        if let Ok(mut m) = map_for_handler.lock() {
                                            m.insert(id, fid);
                                        }
                                    }
                                }
                            }
                            Ok(())
                        },
                    ));
                    let mut token = 0i64;
                    unsafe { recv.add_DevToolsProtocolEventReceived(&h, &mut token) }
                        .map_err(|e| e.to_string())?;
                    // windows-rs 的 COM 接口不实现 Send，塞不进任何托管结构，
                    // 刻意不释放——每个调用漏一个接收器，量级可忽略（capture 先例）
                    std::mem::forget(recv);

                    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                        |_hr, _resp| Ok(()),
                    ));
                    unsafe {
                        core.CallDevToolsProtocolMethod(
                            &HSTRING::from("Runtime.enable"),
                            &HSTRING::from("{}"),
                            &done,
                        )
                    }
                    .map_err(|e| e.to_string())
                })();
                let _ = start_tx.send(started);
            })
            .map_err(|e| AppError::Platform(format!("网页窗口不可用: {e}")))?;

        start_rx
            .recv()
            .map_err(|_| AppError::Platform("上下文收集器没能发起".into()))?
            .map_err(AppError::Platform)?;
        Ok(map)
    }
}

/// 枚举当前 webview 的全部框架 URL（主框架在内，按树序）。
///
/// 深挖分流的入口：拿到清单后逐个 URL 用 [`frame_eval`]（以完整 URL 作
/// 匹配串，天然唯一）在框架里跑识别脚本。等不到执行上下文的框架（懒加载、
/// about:blank）如实跳过——调用方按 Err 处理并记日志。
#[cfg(target_os = "windows")]
pub fn frame_urls(app: &AppHandle, label: &str) -> Result<Vec<String>> {
    use win::cdp_call;

    let ctxs = win::collect_contexts(app, label)?;
    let resp = cdp_call(app, label, "Page.getFrameTree", "{}")?;
    let tree_v: Value = serde_json::from_str(resp.trim())
        .map_err(|e| AppError::Platform(format!("框架树响应不是合法 JSON：{e}")))?;
    if let Some(msg) = tree_v["error"]["message"].as_str() {
        return Err(AppError::Platform(format!("CDP 调用被拒：{msg}")));
    }
    let tree = flatten_frame_tree(&tree_v["result"]);
    if tree.is_empty() {
        return Err(AppError::Platform("框架树为空".into()));
    }

    // 等每个框架的执行上下文到齐（到不齐的跳过，不整次失败）
    let deadline = Instant::now() + CTX_WAIT;
    loop {
        let snapshot = ctxs
            .lock()
            .map(|m| m.clone())
            .unwrap_or_else(|_| HashMap::new());
        let all_resolved = tree
            .iter()
            .all(|(fid, _)| snapshot.values().any(|f| f == fid));
        if all_resolved || Instant::now() >= deadline {
            // 只返回"有地址、有执行上下文"的框架；主框架本就由 page_eval 覆盖
            return Ok(tree
                .iter()
                .filter(|(fid, url)| !url.is_empty() && snapshot.values().any(|f| f == fid))
                .map(|(_, url)| url.clone())
                .collect());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 在 source 匹配 `src_contains` 的框架里执行脚本（宿主特权，跨域无阻）。
///
/// 步骤：装上下文收集器 → 拿框架树 → 按 URL 挑框架 → 等它的执行上下文
/// 出现 → Runtime.evaluate。匹配不到时如实报错并列出框架清单——调用方
/// （深挖分流）据此换关键词重试或落歧义，而不是对着空结果硬编。
#[cfg(target_os = "windows")]
pub fn frame_eval(app: &AppHandle, label: &str, src_contains: &str, js: &str) -> Result<String> {
    use win::cdp_call;

    let ctxs = win::collect_contexts(app, label)?;
    let resp = cdp_call(app, label, "Page.getFrameTree", "{}")?;
    let tree_v: Value = serde_json::from_str(resp.trim())
        .map_err(|e| AppError::Platform(format!("框架树响应不是合法 JSON：{e}")))?;
    if let Some(msg) = tree_v["error"]["message"].as_str() {
        return Err(AppError::Platform(format!("CDP 调用被拒：{msg}")));
    }
    let tree = flatten_frame_tree(&tree_v["result"]);
    if tree.is_empty() {
        return Err(AppError::Platform("框架树为空".into()));
    }

    // 等目标框架的执行上下文出现（懒加载框架可能晚几拍）
    let deadline = Instant::now() + CTX_WAIT;
    loop {
        let snapshot = ctxs
            .lock()
            .map(|m| m.clone())
            .unwrap_or_else(|_| HashMap::new());
        if let Some((ctx_id, url)) = pick_context(&snapshot, &tree, src_contains) {
            let params = serde_json::json!({
                "expression": js,
                "contextId": ctx_id,
                "returnByValue": true,
                "awaitPromise": true,
            })
            .to_string();
            let resp = cdp_call(app, label, "Runtime.evaluate", &params)?;
            return parse_eval_response(resp.trim())
                .map_err(AppError::Platform)
                .map(|s| {
                    // 调试日志：出了问题（找不到/异常）时，最后落一条现场
                    crate::diag::log("frame", &format!("{label} 框架 {url} 执行 OK"));
                    s
                });
        }
        if Instant::now() >= deadline {
            return Err(AppError::Platform(format!(
                "等不到匹配「{src_contains}」框架的执行上下文；框架清单：{:?}",
                tree.iter().map(|(_, u)| u).collect::<Vec<_>>()
            )));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(not(target_os = "windows"))]
pub fn frame_eval(_app: &(), _label: &str, _src_contains: &str, _js: &str) -> Result<String> {
    Err(AppError::Platform("框架手眼仅 Windows 端可用".into()))
}

#[cfg(test)]
mod tests {
    use super::{flatten_frame_tree, parse_eval_response, pick_context, src_matches};
    use serde_json::json;
    use std::collections::HashMap;

    #[test]
    fn 大小写不敏感包含匹配() {
        assert!(src_matches("https://exam.chaoxing.com/preview", "chaoxing"));
        assert!(src_matches("https://Exam.Chaoxing.com/p", "EXAM.CHAOXING"));
        assert!(src_matches("https://a.com/x", ""));
        assert!(!src_matches("https://a.com/x", "b.com"));
    }

    #[test]
    fn 框架树递归展平() {
        let tree = json!({
            "frameTree": {
                "frame": { "frameId": "F1", "url": "https://outer.example/exam" },
                "childFrames": [
                    { "frame": { "frameId": "F2", "url": "https://inner.example/paper" } },
                    { "frame": { "frameId": "F3", "url": "https://ad.example/banner" },
                      "childFrames": [
                        { "frame": { "frameId": "F4", "url": "https://inner2.example/q" } }
                      ] }
                ]
            }
        });
        let flat = flatten_frame_tree(&tree["result"]);
        assert_eq!(
            flat,
            vec![
                ("F1".into(), "https://outer.example/exam".into()),
                ("F2".into(), "https://inner.example/paper".into()),
                ("F3".into(), "https://ad.example/banner".into()),
                ("F4".into(), "https://inner2.example/q".into()),
            ]
        );
    }

    #[test]
    fn 按树序挑第一个有上下文的匹配框架() {
        let tree = vec![
            ("F1".into(), "https://outer.example/x".into()),
            ("F2".into(), "https://inner.example/paper".into()),
            ("F3".into(), "https://inner.example/paper2".into()),
        ];
        // F2 还没上下文（懒加载），应跳到 F3
        let mut ctxs = HashMap::new();
        ctxs.insert(7i64, "F3".to_string());
        assert_eq!(
            pick_context(&ctxs, &tree, "inner.example"),
            Some((7, "https://inner.example/paper2".into()))
        );
        // 空表 → None
        assert_eq!(pick_context(&HashMap::new(), &tree, "inner.example"), None);
        assert_eq!(pick_context(&ctxs, &tree, "nomatch"), None);
    }

    #[test]
    fn 解析执行响应() {
        // 正常：JS 返回了 JSON.stringify 的字符串
        let ok = json!({
            "id": 3,
            "result": { "result": { "type": "string", "value": "{\"href\":\"https://x/q\"}" } }
        });
        assert_eq!(
            parse_eval_response(&ok.to_string()).unwrap(),
            serde_json::to_string(&json!("{\"href\":\"https://x/q\"}")).unwrap()
        );
        // 对象返回值原样序列化
        let obj = json!({
            "result": { "result": { "type": "object", "value": { "a": 1 } } }
        });
        assert_eq!(parse_eval_response(&obj.to_string()).unwrap(), "{\"a\":1}");
        // undefined → 字面量（与 ExecuteScript 约定一致）
        let undef = json!({ "result": { "result": { "type": "undefined" } } });
        assert_eq!(parse_eval_response(&undef.to_string()).unwrap(), "undefined");
        // 页面异常
        let exc = json!({
            "result": { "exceptionDetails": { "exception": { "description": "TypeError: x is not a function" } } }
        });
        assert!(parse_eval_response(&exc.to_string()).unwrap_err().contains("TypeError"));
        // 响应级错误
        let err = json!({ "error": { "message": "Cannot find context" } });
        assert!(parse_eval_response(&err.to_string()).unwrap_err().contains("Cannot find context"));
    }
}
