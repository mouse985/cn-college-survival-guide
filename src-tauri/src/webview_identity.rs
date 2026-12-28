//! Windows 桌面 Edge 身份：把内嵌 WebView2 的网络与 JS 指纹对齐真实 Edge。
//!
//! WebView2 的原生 UA 虽然带 `Edg/`，但 Client Hints 会多出
//! `Microsoft Edge WebView2` 品牌，页面还能通过 `window.chrome.webview`
//! 直接认出宿主。这里只做身份层修正，不拦截页面脚本、不改响应：
//!
//! 1. `Network.setUserAgentOverride`：UA、`navigator.userAgentData`、
//!    `sec-ch-ua` 请求头统一成桌面 Edge 159（本机 WebView2/Edge 运行时版本）；
//! 2. `Page.addScriptToEvaluateOnNewDocument`：在页面脚本之前移除
//!    `chrome.webview`，主 frame 与子 frame 都生效；
//! 3. wry 的 `window.ipc` 已在 `vendor/wry` 里改成闭包持有绑定的原生
//!    `postMessage`，所以移除 `chrome.webview` 后 Tauri 的 IPC 回退仍然可用。
//!
//! 必须在**非主线程**调用：`with_webview` 会把闭包投递到 UI 线程，在 UI
//! 线程里等自己会死锁。调用方负责在首次导航之前完成安装；之后的同 webview
//! 导航、history 回退、刷新都会沿用这两项设置。

#![cfg(target_os = "windows")]

use std::sync::mpsc;
use std::time::{Duration, Instant};

use tauri::{Webview, Wry};
use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
use windows::core::HSTRING;

/// 与真实桌面 Edge 159 的 reduced UA 一致。
const EDGE_UA: &str = crate::platform::DESKTOP_UA;

/// 从本机 Edge 159.0.4402.78（与 WebView2 运行时同版本）抓到的 UA-CH
/// 元数据：品牌顺序、完整版本、平台版本都按真实桌面 Edge 填写。Edge 升级后
/// 需要同步刷新这里；`sec-ch-ua` 低熵品牌走上面的 override，不读这份 JSON。
const EDGE_UA_METADATA: &str = r#"{"brands":[{"brand":"Microsoft Edge","version":"159"},{"brand":"Not/A)Brand","version":"8"},{"brand":"Chromium","version":"159"}],"fullVersionList":[{"brand":"Microsoft Edge","version":"159.0.4402.78"},{"brand":"Not/A)Brand","version":"8.0.0.0"},{"brand":"Chromium","version":"159.0.8154.113"}],"platform":"Windows","platformVersion":"19.0.0","architecture":"x86","model":"","mobile":false,"bitness":"64","wow64":false,"formFactors":["Desktop"]}"#;

/// 页面脚本执行前移除 WebView2 宿主对象。`chrome.webview` 在真实桌面 Edge
/// 里不存在；只删 configurable 自有属性，失败时静默保留，不影响浏览。
const HIDE_WEBVIEW2_JS: &str = r#"(function(){
  try {
    var c = window.chrome;
    if (!c) return;
    var d = Object.getOwnPropertyDescriptor(c, 'webview');
    if (d && d.configurable) {
      delete c.webview;
    } else if (c.webview) {
      try { Object.defineProperty(c, 'webview', { value: undefined, configurable: true }); } catch (e) {}
    }
  } catch (e) {}
})();"#;

type StageResult = (&'static str, Result<(), String>);

/// 给一个内容 webview 安装桌面 Edge 身份。返回时两个 CDP 调用都已被
/// WebView2 确认完成，随后再导航即可保证第一份文档就是干净的。
pub(crate) fn apply_edge_desktop(wv: &Webview<Wry>) -> Result<(), String> {
    let (tx, rx) = mpsc::channel::<StageResult>();
    let tx_dispatch = tx.clone();
    drop(tx);

    let ua_params = format!(
        r#"{{"userAgent":"{EDGE_UA}","platform":"Win32","userAgentMetadata":{EDGE_UA_METADATA}}}"#
    );
    let hide_params = serde_json::json!({ "source": HIDE_WEBVIEW2_JS }).to_string();

    wv.with_webview(move |pw| {
        // COM 完成回调句柄不是 Send，只能在投递到 UI 线程的闭包内部创建。
        let tx_ua = tx_dispatch.clone();
        let ua_handler =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, _res| {
                let r = if hr.is_ok() {
                    Ok(())
                } else {
                    Err(format!("Network.setUserAgentOverride 失败：{:?}", hr.err()))
                };
                let _ = tx_ua.send(("ua", r));
                Ok(())
            }));
        let tx_hide = tx_dispatch.clone();
        let hide_handler =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, _res| {
                let r = if hr.is_ok() {
                    Ok(())
                } else {
                    Err(format!(
                        "Page.addScriptToEvaluateOnNewDocument 失败：{:?}",
                        hr.err()
                    ))
                };
                let _ = tx_hide.send(("hide", r));
                Ok(())
            }));
        let core = match unsafe { pw.controller().CoreWebView2() } {
            Ok(core) => core,
            Err(e) => {
                let _ = tx_dispatch.send(("dispatch", Err(format!("取 CoreWebView2 失败：{e}"))));
                return;
            }
        };
        let dispatched = unsafe {
            core.CallDevToolsProtocolMethod(
                &HSTRING::from("Network.setUserAgentOverride"),
                &HSTRING::from(ua_params.as_str()),
                &ua_handler,
            )
            .and_then(|_| {
                core.CallDevToolsProtocolMethod(
                    &HSTRING::from("Page.addScriptToEvaluateOnNewDocument"),
                    &HSTRING::from(hide_params.as_str()),
                    &hide_handler,
                )
            })
        };
        if let Err(e) = dispatched {
            let _ = tx_dispatch.send(("dispatch", Err(format!("CDP 调用提交失败：{e}"))));
        }
    })
    .map_err(|e| format!("提交 Edge 身份失败：{e}"))?;

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut ua_done: Option<Result<(), String>> = None;
    let mut hide_done: Option<Result<(), String>> = None;
    let mut dispatch_err: Option<String> = None;
    while (ua_done.is_none() || hide_done.is_none()) && dispatch_err.is_none() {
        let remain = deadline.saturating_duration_since(Instant::now());
        if remain.is_zero() {
            break;
        }
        match rx.recv_timeout(remain) {
            Ok(("ua", r)) => ua_done = Some(r),
            Ok(("hide", r)) => hide_done = Some(r),
            Ok(("dispatch", Err(e))) => dispatch_err = Some(e),
            Ok((_, Ok(()))) => {}
            Ok((stage, Err(e))) => return Err(format!("{stage}: {e}")),
            Err(_) => break,
        }
    }
    if let Some(e) = dispatch_err {
        return Err(e);
    }
    match (ua_done, hide_done) {
        (Some(Ok(())), Some(Ok(()))) => Ok(()),
        (ua, hide) => {
            let mut pending = Vec::new();
            if ua.is_none() {
                pending.push("UA override");
            }
            if hide.is_none() {
                pending.push("chrome.webview 隐藏脚本");
            }
            if pending.is_empty() {
                // 两个阶段都有结果但至少一个不是 Ok，前面的分支已经返回；
                // 这里只兜底，保持错误信息可读。
                Err("Edge 身份安装失败".to_string())
            } else {
                Err(format!("Edge 身份安装超时：{} 未完成", pending.join("、")))
            }
        }
    }
}
