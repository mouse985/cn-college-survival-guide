//! external-link：把 http/https 链接交给系统浏览器打开。
//!
//! ## 为什么不直接在页面上写 `<a href>`
//!
//! 安卓端主界面只有一个 WebView，任何 `<a>` 导航都会把青签自己的页面整页替换掉，
//! 挂在页面上的返回键监听器随之失效，用户会被困在网页里（同 `platform::browse_web`
//! 的注释）。`target="_blank"` 在 Tauri 的安卓 WebView 里也不会新开窗口，而是被丢弃，
//! 看起来就是「点了没反应」。
//!
//! ## 两端各走各的原生通道
//!
//! 安卓用 `Intent.ACTION_VIEW` 拉起用户自己的浏览器，Windows 用 `ShellExecuteW`。
//! 两条都是各自平台的标准做法，不存在「一端不支持就换个近似方式」的降级：
//! 其余平台直接报错。

use crate::error::{AppError, Result};
use tauri::plugin::{Builder, TauriPlugin};
use tauri::{Manager, Wry};

/// 只放行 http / https。
///
/// `intent://`、`file://`、`market://` 交给系统会变成「启动任意组件」，
/// 这里只服务于展示型链接，没有理由开口子。
fn check_url(url: &str) -> Result<()> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(AppError::Platform(format!(
            "只能打开 http/https 链接：{url}"
        )));
    }
    Ok(())
}

#[cfg(target_os = "android")]
pub struct ExternalLink(tauri::plugin::PluginHandle<Wry>);

#[cfg(target_os = "android")]
impl ExternalLink {
    fn open(&self, url: &str) -> Result<()> {
        self.0
            .run_mobile_plugin::<serde_json::Value>("open", serde_json::json!({ "url": url }))
            .map(|_| ())
            .map_err(|e| AppError::Platform(format!("打开系统浏览器失败: {e}")))
    }
}

#[cfg(target_os = "windows")]
pub struct ExternalLink;

#[cfg(target_os = "windows")]
impl ExternalLink {
    fn open(&self, url: &str) -> Result<()> {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::{HSTRING, PCWSTR};

        let operation = HSTRING::from("open");
        let file = HSTRING::from(url);
        let ret = unsafe {
            ShellExecuteW(
                None,
                &operation,
                &file,
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        // ShellExecuteW 的返回值不是 HRESULT：大于 32 才算成功，其余是 SE_ERR_* 错误码
        let code = ret.0 as isize;
        if code <= 32 {
            return Err(AppError::Platform(format!(
                "打开系统浏览器失败（ShellExecute 返回 {code}）"
            )));
        }
        Ok(())
    }
}

#[cfg(all(not(target_os = "android"), not(target_os = "windows")))]
pub struct ExternalLink;

#[cfg(all(not(target_os = "android"), not(target_os = "windows")))]
impl ExternalLink {
    fn open(&self, _url: &str) -> Result<()> {
        Err(AppError::Platform("外部链接仅安卓/Windows 端可用".into()))
    }
}

/// 初始化插件：安卓注册 Kotlin 宿主类，桌面端只存一个无状态的句柄
pub fn init() -> TauriPlugin<Wry> {
    Builder::new("external-link")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            {
                let handle = api
                    .register_android_plugin("com.qingqian.app", "ExternalLinkPlugin")
                    .map_err(|e| e.to_string())?;
                app.manage(ExternalLink(handle));
            }
            #[cfg(not(target_os = "android"))]
            {
                let _ = api;
                app.manage(ExternalLink);
            }
            Ok(())
        })
        .build()
}

/// 插件调用必须回主线程，这里同步等结果（理由同 `permissions::call`）
#[cfg(target_os = "android")]
fn call<R: Send + 'static>(
    app: &tauri::AppHandle,
    f: impl FnOnce(&ExternalLink) -> Result<R> + Send + 'static,
) -> Result<R> {
    const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
    let handle = app.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let result = match handle.try_state::<ExternalLink>() {
            Some(link) => f(&link),
            None => Err(AppError::Platform("外部链接插件尚未注册".into())),
        };
        let _ = tx.send(result);
    })
    .map_err(|e| AppError::Platform(format!("外部链接插件调用失败: {e}")))?;
    rx.recv_timeout(CALL_TIMEOUT)
        .map_err(|e| AppError::Platform(format!("外部链接插件结果读取失败: {e}")))?
}

/// 用系统浏览器打开外部链接（备案号、公告等）
#[tauri::command]
pub fn open_external_link(app: tauri::AppHandle, url: String) -> Result<()> {
    open_in_system_browser(&app, &url)
}

/// crate 内共用的「交给系统浏览器」入口。
///
/// 更新流程（`update::install_update` 桌面分支）也走这条通道：
/// 桌面端没有 DownloadManager，安装包下载本来就是浏览器的事。
pub(crate) fn open_in_system_browser(app: &tauri::AppHandle, url: &str) -> Result<()> {
    check_url(url)?;

    #[cfg(target_os = "android")]
    let result = {
        // call 要求闭包 'static：先把 &str 变成 String 再移进闭包，
        // 否则借用会逃逸出 open_in_system_browser 的函数体。
        let url = url.to_string();
        call(app, move |link| link.open(&url))
    };

    #[cfg(not(target_os = "android"))]
    let result = app.state::<ExternalLink>().open(url);

    result
}
