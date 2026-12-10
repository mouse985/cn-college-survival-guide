//! Windows 端平台实现：WebView2 窗口、页内写回与浏览增强。

mod adblock;
mod geo;
mod nav;
mod page;
mod scripts;
mod window;
#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use tauri::AppHandle;

use crate::error::{AppError, Result};

use nav::normalize_target;
use scripts::DONE_MARK;
use window::{
    build_injected_window, build_window, clear_disk_cache, format_cookies, inject_cookies,
    parse_url, window_alive,
};

pub use geo::refresh_mock_geolocation;
pub(crate) use geo::mock_geo_script;
pub use page::{
    dump_dom_path, install_page_bridge, page_click_option, page_detect, page_detect_lines,
    page_eval, page_fetch_bytes, page_glow, page_resolve_attachment, page_say, page_set_code,
    page_set_fields, page_set_prose, page_show_report, page_step_by, page_upload_files,
    window_cookies, UploadOutcome,
};
pub use window::{BROWSER_WINDOW, BROWSE_WINDOW, CERT_WINDOW};
pub(crate) use page::{boot_script, watch_extra_tab};

pub struct PlatformWeb {
    app: AppHandle,
}

impl PlatformWeb {
    pub(super) fn new(app: AppHandle) -> Self {
        Self { app }
    }

    pub(super) fn browse(&self, url: &str, _account: &str) -> Result<()> {
        let window = build_window(&self.app, BROWSE_WINDOW, false, true)?;
        clear_disk_cache(&window, "");
        window
            .navigate(parse_url(url)?)
            .map_err(|e| AppError::Platform(format!("打开网页失败: {e}")))
    }

    pub(super) fn cert(&self, url: &str, _cookies: &str, _token: &str, account: &str) -> Result<()> {
        let window = build_injected_window(
            &self.app,
            CERT_WINDOW,
            "青签 · 认证",
            480.0,
            840.0,
            false,
            false,
            true,
            true,
            account,
            None,
        )?;
        clear_disk_cache(&window, account);
        window
            .navigate(parse_url(url)?)
            .map_err(|e| AppError::Platform(format!("打开认证页失败: {e}")))
    }

    pub(super) fn browser(&self, url: &str, _account: &str) -> Result<()> {
        // 多标签浏览器：顶部自有工具栏 + 每标签一个内容 webview，工具栏不压页面
        crate::diag::log("web", &format!("内置浏览器打开 {url}"));
        crate::browser::open(&self.app, url)
    }

    /// 带登录态打开内置浏览器（入口 7 考试直达用）
    ///
    /// 浏览器窗口默认复用 WebView2 自己的持久 Cookie；多账号场景下那可能是
    /// 上一个账号的登录态，考试会直接跳回登录页或提示无权。这里先注入本次
    /// 账号的 Cookie 再导航，和认证页走同一条注入路径。
    pub(super) fn browser_authed(&self, url: &str, cookies: &str, account: &str) -> Result<()> {
        let target = normalize_target(url)?;
        let txvip = if crate::txvip::should_handle(target.as_str()) {
            Some(crate::txvip::ensure_server(self.app.clone())?)
        } else {
            None
        };
        let window = build_injected_window(
            &self.app,
            BROWSER_WINDOW,
            "青签 · 浏览器",
            1024.0,
            800.0,
            true,
            true,
            true,
            true,
            account,
            txvip,
        )?;
        clear_disk_cache(&window, account);
        if !cookies.trim().is_empty() {
            inject_cookies(&window, target.as_str(), cookies)?;
        }
        crate::diag::log("web", &format!("内置浏览器（注入登录态）导航到 {target}"));
        window
            .navigate(target)
            .map_err(|e| AppError::Platform(format!("打开网页失败: {e}")))
    }

    pub(super) fn login(&self, url: &str) -> Result<String> {
        let label = "platform-web-login";
        let window = build_window(&self.app, label, false, false)?;
        window
            .clear_all_browsing_data()
            .map_err(|e| AppError::Platform(format!("清空网页数据失败: {e}")))?;
        window
            .navigate(parse_url(url)?)
            .map_err(|e| AppError::Platform(format!("打开登录页失败: {e}")))?;

        let deadline = Instant::now() + Duration::from_secs(600);
        loop {
            if !window_alive(&self.app, label) {
                return Err(AppError::Platform("登录窗口被关闭，未完成登录".into()));
            }
            if let Ok(list) = window.cookies() {
                if list
                    .iter()
                    .any(|c| c.name() == "token" && !c.value().is_empty())
                {
                    let text = format_cookies(&list);
                    let _ = window.close();
                    return Ok(text);
                }
            }
            if Instant::now() >= deadline {
                let _ = window.close();
                return Err(AppError::Platform("网页登录超时（10 分钟）".into()));
            }
            std::thread::sleep(Duration::from_millis(400));
        }
    }

    pub(super) fn captcha(&self, url: &str, cookies: &str) -> Result<String> {
        let label = "platform-web-captcha";
        let window = build_window(&self.app, label, true, false)?;
        inject_cookies(&window, url, cookies)?;
        window
            .navigate(parse_url(url)?)
            .map_err(|e| AppError::Platform(format!("打开验证页失败: {e}")))?;

        let mut last = String::new();
        loop {
            if !window_alive(&self.app, label) {
                break;
            }
            if let Ok(list) = window.cookies() {
                last = format_cookies(&list);
            }
            if let Ok(title) = window.title() {
                if title.contains(DONE_MARK) {
                    let text = format_cookies(&window.cookies().unwrap_or_default());
                    let _ = window.close();
                    return Ok(text);
                }
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        if last.is_empty() {
            return Err(AppError::Platform("验证窗口关闭前没有读到登录信息".into()));
        }
        Ok(last)
    }
}
