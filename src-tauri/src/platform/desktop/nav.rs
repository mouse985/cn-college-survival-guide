//! 地址归一化与页内跳转闸门。
//!
//! 地址规则只此一份：页面地址栏脚本、命令处理与测试都以这里为准。

use tauri::WebviewWindow;

use crate::error::{AppError, Result};
use crate::platform::BROWSER_HOME;

use super::page::PAGE_GUARD;

pub(crate) fn install_navigation_guard(window: &WebviewWindow) -> Result<()> {
    use webview2_com::NavigationStartingEventHandler;

    let (tx, rx) = std::sync::mpsc::channel();
    window
        .with_webview(move |wv| {
            let result = (|| -> std::result::Result<(), String> {
                let core = unsafe { wv.controller().CoreWebView2() }.map_err(|e| e.to_string())?;
                let handler = NavigationStartingEventHandler::create(Box::new(
                    move |_sender, args| {
                        let Some(args) = args else { return Ok(()) };
                        if !PAGE_GUARD.load(std::sync::atomic::Ordering::SeqCst) {
                            return Ok(());
                        }
                        let mut user = windows::core::BOOL::default();
                        unsafe { args.IsUserInitiated(&mut user)? };
                        if !user.as_bool() {
                            return Ok(());
                        }
                        unsafe { args.SetCancel(true)? };
                        crate::diag::log("web", "答题中，已拦截一次手动页面跳转");
                        Ok(())
                    },
                ));
                let mut token = 0i64;
                unsafe { core.add_NavigationStarting(&handler, &mut token) }
                    .map_err(|e| e.to_string())?;
                Ok(())
            })();
            let _ = tx.send(result);
        })
        .map_err(|e| AppError::Platform(format!("安装页面跳转闸门失败: {e}")))?;

    rx.recv()
        .map_err(|e| AppError::Platform(format!("读取页面跳转闸门结果失败: {e}")))?
        .map_err(|e| AppError::Platform(format!("安装页面跳转闸门失败: {e}")))
}

pub(crate) fn normalize_target(input: &str) -> Result<tauri::Url> {
    let raw = input.trim();
    if raw.is_empty() {
        return BROWSER_HOME
            .parse()
            .map_err(|e| AppError::Platform(format!("默认首页无效: {e}")));
    }
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return raw
            .parse()
            .map_err(|e| AppError::Platform(format!("网页地址无效: {e}")));
    }
    if !raw.chars().any(char::is_whitespace) && raw.contains('.') {
        return format!("https://{raw}")
            .parse()
            .map_err(|e| AppError::Platform(format!("网页地址无效: {e}")));
    }
    let mut url = tauri::Url::parse("https://www.bing.com/search")
        .map_err(|e| AppError::Platform(format!("搜索地址无效: {e}")))?;
    url.query_pairs_mut().append_pair("q", raw);
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 空地址回必应首页() {
        let url = normalize_target("   ").unwrap();
        assert_eq!(url.as_str(), BROWSER_HOME);
    }

    #[test]
    fn 带协议的地址原样通过() {
        let url = normalize_target("https://ims.rencaiya.vip/x?a=1").unwrap();
        assert_eq!(url.as_str(), "https://ims.rencaiya.vip/x?a=1");
    }

    #[test]
    fn 裸域名补上https() {
        let url = normalize_target("passport2.chaoxing.com").unwrap();
        assert_eq!(url.as_str(), "https://passport2.chaoxing.com/");
    }

    #[test]
    fn 中文搜索词交给必应() {
        let url = normalize_target("近代史 题库").unwrap();
        assert_eq!(url.host_str(), Some("www.bing.com"));
        let q = url
            .query_pairs()
            .find(|(k, _)| k == "q")
            .map(|(_, v)| v.to_string())
            .expect("搜索地址必须带 q 参数");
        assert_eq!(q, "近代史 题库");
    }
}
