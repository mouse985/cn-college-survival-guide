use std::collections::BTreeMap;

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
    rencaiya_login_url_to(RENCAIYA_HOME)
}

/// 登录页，登录成功后回到 `to`。
///
/// 认证页在「这份身份还没登录过」时会用它：登录完成就直接落回认证页，
/// 用户不用再点一次卡片。
pub fn rencaiya_login_url_to(to: &str) -> String {
    let mut url = "http://sso.rencaiya.vip/user/login"
        .parse::<tauri::Url>()
        .expect("固定的登录地址必须能解析");
    url.query_pairs_mut().append_pair("redirect", to);
    url.to_string()
}

/// 桌面 Edge 的 reduced UA（与 `webview_identity` 的 CDP 覆盖保持一致）。
/// 具体身份安装见 `crate::webview_identity::apply_edge_desktop`。
pub const DESKTOP_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36 Edg/159.0.0.0";

/// 多标签浏览器默认身份环境（accounts/<id>/browser）的 CDP 调试端口，
/// 外部 AI 的唯一入口（协议见 docs/内置浏览器智能体接管.md）。
///
/// 每个 WebView2 环境（user data folder）是独立浏览器进程，调试端口必须
/// 各自显式声明——历史教训：进程级环境变量给所有环境塞同一个 9222，
/// 被默认环境抢占后标签整体对外不可见。动态端口的读取方式：
/// 对应身份目录下的 `DevToolsActivePort` 文件。
pub const REMOTE_DEBUG_PORT: u16 = 9223;

/// wry 对 WebView2 环境的默认启动参数（见 wry create_environment）。
/// 显式传 additional_browser_args 会**整体替换**这份默认值，所以凡是
/// 需要定制调试端口的创建点，都必须先把默认值带上，再追加调试参数。
const WRY_DEFAULT_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required";

/// 组装一个环境的启动参数：wry 默认参数 + 指定的 CDP 调试端口
pub fn browser_args_with_debug_port(port: u16) -> String {
    format!("{WRY_DEFAULT_ARGS} --remote-debugging-port={port}")
}

#[cfg(target_os = "android")]
pub use android::PlatformWeb;
#[cfg(target_os = "windows")]
pub use desktop::PlatformWeb;
#[cfg(all(not(target_os = "android"), not(target_os = "windows")))]
pub use stub::PlatformWeb;

#[cfg(target_os = "windows")]
#[allow(unused_imports)]
pub use desktop::{
    dump_dom_path, frame_eval, frame_urls, page_click_option, page_detect, page_detect_all,
    page_detect_in, page_detect_lines, page_eval, page_fetch_bytes, page_glow,
    page_resolve_attachment, page_set_code, page_set_fields, page_set_prose, page_show_report,
    page_step_by, page_upload_files, refresh_mock_geolocation, window_cookies, UploadOutcome,
    BROWSE_WINDOW,
};
#[cfg(target_os = "windows")]
pub(crate) use desktop::{
    desktop_ua_script, inject_cookies_webview, install_browser_tab_guard,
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

/// 认证/考试标签的启动脚本：保留防失焦守卫（考试页会查页面失焦）。
#[cfg(target_os = "windows")]
pub(crate) fn cert_boot_script() -> String {
    desktop::cert_boot_script()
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

/// 网页登录：返回（整套 cookie 文本, 页面 localStorage 快照）
pub async fn login_web(app: &AppHandle, url: &str) -> Result<(String, BTreeMap<String, String>)> {
    let app = app.clone();
    let url = url.to_string();
    tauri::async_runtime::spawn_blocking(move || app.state::<PlatformWeb>().login(&url))
        .await
        .map_err(|e| AppError::Platform(format!("网页登录任务执行失败: {e}")))?
}

/// 把网页登录用的临时身份整体归入平台账号节点。
///
/// 登录时 uid 未知，只能用临时身份；uid 拿到后调用它，把这份 WebView2 身份
/// 搬进 `platforms/<平台>/<uid>/webview`。之后认证/考试窗口直接用节点身份，
/// 登录态不再丢失。
pub async fn adopt_login_web(app: &AppHandle, uid: &str) -> Result<()> {
    let app = app.clone();
    let uid = uid.to_string();
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<PlatformWeb>().adopt_login_profile(&uid)
    })
    .await
    .map_err(|e| AppError::Platform(format!("归档登录身份任务执行失败: {e}")))?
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
    platform: crate::models::Platform,
) -> Result<String> {
    let app = app.clone();
    let url = url.to_string();
    let cookies = cookies.to_string();
    let account = account.to_string();
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<PlatformWeb>()
            .browser_authed(&url, &cookies, &account, platform)
    })
    .await
    .map_err(|e| AppError::Platform(format!("打开浏览器任务执行失败: {e}")))?
}

pub async fn solve_captcha(
    app: &AppHandle,
    url: &str,
    cookies: &str,
    platform: crate::models::Platform,
    account: &str,
) -> Result<String> {
    let app = app.clone();
    let url = url.to_string();
    let cookies = cookies.to_string();
    let account = account.to_string();
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<PlatformWeb>()
            .captcha(&url, &cookies, platform, &account)
    })
    .await
    .map_err(|e| AppError::Platform(format!("验证码验证任务执行失败: {e}")))?
}

/// 打开认证答题页
///
/// 桌面端把认证页开成内置浏览器的一个标签，身份直接用平台账号节点目录
/// （登录时那份浏览器身份），不再注入 cookie；`cookies` / `token` 只给安卓端
/// 用来在进页前换成这个账号的登录态。
pub async fn open_cert_web(
    app: &AppHandle,
    url: &str,
    cookies: &str,
    token: &str,
    account: &str,
    platform: crate::models::Platform,
) -> Result<()> {
    let app = app.clone();
    let url = url.to_string();
    let cookies = cookies.to_string();
    let token = token.to_string();
    let account = account.to_string();
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<PlatformWeb>()
            .cert(&url, &cookies, &token, &account, platform)
    })
    .await
    .map_err(|e| AppError::Platform(format!("打开认证页任务执行失败: {e}")))?
}
