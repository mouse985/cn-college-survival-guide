use tauri::{
    AppHandle, Manager, Wry,
    plugin::{Builder, TauriPlugin},
};

use crate::error::{AppError, Result};

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "windows")]
mod desktop;
#[cfg(all(not(target_os = "android"), not(target_os = "windows")))]
mod stub;

pub const BROWSER_HOME: &str = "https://www.bing.com/";

pub const RENCAIYA_HOME: &str = "https://ims.rencaiya.vip/workbench/workbenchhomepage";

pub fn rencaiya_login_url() -> String {
    format!("http://sso.rencaiya.vip/user/login?redirect={RENCAIYA_HOME}")
}

pub const DESKTOP_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[cfg(target_os = "android")]
pub use android::PlatformWeb;
#[cfg(target_os = "windows")]
pub use desktop::PlatformWeb;
#[cfg(all(not(target_os = "android"), not(target_os = "windows")))]
pub use stub::PlatformWeb;

#[cfg(target_os = "windows")]
#[allow(unused_imports)]
pub use desktop::{
    dump_dom_path, page_click_option, page_detect, page_detect_lines, page_eval, page_fetch_bytes,
    page_glow, page_resolve_attachment, page_say, page_set_code, page_set_fields, page_set_prose,
    page_show_report, page_step_by, page_upload_files, refresh_mock_geolocation, window_cookies,
    UploadOutcome, BROWSER_WINDOW, BROWSE_WINDOW, CERT_WINDOW,
};
#[cfg(target_os = "windows")]
pub use desktop::install_page_bridge;
#[cfg(target_os = "windows")]
pub(crate) use desktop::mock_geo_script;
#[cfg(all(not(target_os = "android"), not(target_os = "windows")))]
pub use stub::install_page_bridge;

/// 多标签浏览器内容 webview 的启动脚本（含小白点与 Alt+G）。
#[cfg(target_os = "windows")]
pub(crate) fn page_boot_script() -> String {
    desktop::boot_script()
}

/// 把多标签浏览器的一个标签登记进通用答题轮询。
#[cfg(target_os = "windows")]
pub(crate) fn watch_browser_tab(app: &AppHandle, label: &str) {
    desktop::watch_extra_tab(app, label);
}

pub fn init() -> TauriPlugin<Wry> {
    Builder::new("platform-web")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            {
                let handle = api
                    .register_android_plugin("com.qingqian.app", "PlatformWebPlugin")
                    .map_err(|e| e.to_string())?;
                app.manage(PlatformWeb(handle));
            }
            #[cfg(target_os = "windows")]
            {
                let _ = api;
                app.manage(PlatformWeb::new(app.app_handle().clone()));
            }
            #[cfg(all(not(target_os = "android"), not(target_os = "windows")))]
            {
                let _ = api;
                app.manage(PlatformWeb);
            }
            Ok(())
        })
        .build()
}

pub async fn login_web(app: &AppHandle, url: &str) -> Result<String> {
    let app = app.clone();
    let url = url.to_string();
    tauri::async_runtime::spawn_blocking(move || app.state::<PlatformWeb>().login(&url))
        .await
        .map_err(|e| AppError::Platform(format!("网页登录任务执行失败: {e}")))?
}

pub async fn browse_web(app: &AppHandle, url: &str) -> Result<()> {
    let app = app.clone();
    let url = url.to_string();
    tauri::async_runtime::spawn_blocking(move || app.state::<PlatformWeb>().browse(&url, ""))
        .await
        .map_err(|e| AppError::Platform(format!("打开网页任务执行失败: {e}")))?
}

pub async fn open_browser_web(app: &AppHandle, url: &str) -> Result<()> {
    let app = app.clone();
    let url = url.to_string();
    tauri::async_runtime::spawn_blocking(move || app.state::<PlatformWeb>().browser(&url, ""))
        .await
        .map_err(|e| AppError::Platform(format!("打开浏览器任务执行失败: {e}")))?
}

/// 安卓内置浏览器地址栏的本地导航（qq学习通 / qq博思）留下的平台。
///
/// 浏览页是独立 Activity，结束时只能把平台写进一次性标记；主界面回到前台后
/// 由前端调用本命令取走。桌面端改用 `app://platform` 事件，这里恒为 None。
pub async fn take_pending_browser_platform(app: &AppHandle) -> Result<Option<String>> {
    #[cfg(target_os = "android")]
    {
        let app = app.clone();
        let joined = tauri::async_runtime::spawn_blocking(move || {
            app.state::<PlatformWeb>().take_pending_platform()
        })
        .await;
        return joined.map_err(|e| AppError::Platform(format!("读取浏览器跳转失败: {e}")))?;
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Ok(None)
    }
}

pub async fn open_browser_web_authed(
    app: &AppHandle,
    url: &str,
    cookies: &str,
    account: &str,
) -> Result<()> {
    let app = app.clone();
    let url = url.to_string();
    let cookies = cookies.to_string();
    let account = account.to_string();
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<PlatformWeb>()
            .browser_authed(&url, &cookies, &account)
    })
    .await
    .map_err(|e| AppError::Platform(format!("打开浏览器任务执行失败: {e}")))?
}

pub async fn solve_captcha(app: &AppHandle, url: &str, cookies: &str) -> Result<String> {
    let app = app.clone();
    let url = url.to_string();
    let cookies = cookies.to_string();
    tauri::async_runtime::spawn_blocking(move || app.state::<PlatformWeb>().captcha(&url, &cookies))
        .await
        .map_err(|e| AppError::Platform(format!("验证码验证任务执行失败: {e}")))?
}

pub async fn open_cert_web(
    app: &AppHandle,
    url: &str,
    cookies: &str,
    token: &str,
    account: &str,
) -> Result<()> {
    let app = app.clone();
    let url = url.to_string();
    let cookies = cookies.to_string();
    let token = token.to_string();
    let account = account.to_string();
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<PlatformWeb>()
            .cert(&url, &cookies, &token, &account)
    })
    .await
    .map_err(|e| AppError::Platform(format!("打开认证页任务执行失败: {e}")))?
}
