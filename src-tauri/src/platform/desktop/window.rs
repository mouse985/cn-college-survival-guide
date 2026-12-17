//! Windows 端网页窗口：创建、缓存清理与 Cookie 注入。
//!
//! 认证/考试窗口与普通浏览窗口共用这里的构建逻辑，差异只通过参数表达。

use std::time::{Duration, Instant};

use tauri::webview::PlatformWebview;
use tauri::{AppHandle, Manager, Webview, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Wry};

use crate::error::{AppError, Result};

use super::geo::{mock_geo_script, mock_geo_update_script};
use super::scripts::INJECT_BUTTON_JS;

/// 公告/协议链接用的独立浏览窗口（无工具栏）
pub const BROWSE_WINDOW: &str = "platform-web-browse";

/// 清掉 WebView2 的磁盘缓存（图片、样式、脚本），保留 Cookie 与本地存储
///
/// 认证页左侧的参考照片、头像是服务器上的固定 URL，WebView2 会一直命中磁盘
/// 缓存，换过证件照的账号每次打开还是旧图。这里在导航前清 DISK_CACHE，让页面
/// 资源全部重新拉取；只清缓存，不动登录态。
///
/// 清理是异步 COM 调用，而 `with_webview` 的闭包跑在 UI 线程：在闭包里等回调
/// 会死锁（回调也要 UI 线程的消息泵）。所以闭包只负责发起，等待放到闭包外，
/// 并且带 1.5 秒超时——缓存清不掉不该把认证流程卡死。
pub(super) fn clear_disk_cache(window: &WebviewWindow, account: &str) {
    use std::sync::{Arc, Condvar, Mutex};
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Profile2, ICoreWebView2_13,
        COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE,
    };
    use windows::core::Interface;

    let tag = if account.is_empty() {
        String::new()
    } else {
        format!("账号 {account}：")
    };
    let started = Instant::now();
    crate::diag::log("web", &format!("{tag}开始清理页面缓存（图片/样式/脚本）"));

    let gate: Arc<(Mutex<bool>, Condvar)> = Arc::new((Mutex::new(false), Condvar::new()));
    let done = gate.clone();
    let failed = gate.clone();
    let dispatched = window.with_webview(move |webview| {
        let issued = (|| -> windows::core::Result<()> {
            let core = unsafe { webview.controller().CoreWebView2()? };
            let profile = unsafe { core.cast::<ICoreWebView2_13>()?.Profile()? };
            let profile2: ICoreWebView2Profile2 = profile.cast()?;
            let handler = webview2_com::ClearBrowsingDataCompletedHandler::create(Box::new(
                move |_hr| {
                    let (lock, cv) = &*done;
                    *lock.lock().unwrap() = true;
                    cv.notify_all();
                    Ok(())
                },
            ));
            unsafe {
                profile2.ClearBrowsingData(COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE, &handler)
            }
        })();
        if issued.is_err() {
            let (lock, cv) = &*failed;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
    });
    if let Err(e) = dispatched {
        crate::diag::log("web", &format!("{tag}清理页面缓存失败：{e}"));
        return;
    }
    let (lock, cv) = &*gate;
    match cv.wait_timeout_while(lock.lock().unwrap(), Duration::from_millis(1500), |done| !*done) {
        Ok((_, timeout)) if timeout.timed_out() => {
            crate::diag::log(
                "web",
                &format!(
                    "{tag}清理页面缓存超时（{} ms），按已清理处理继续打开页面",
                    started.elapsed().as_millis()
                ),
            );
        }
        Ok(_) => crate::diag::log(
            "web",
            &format!(
                "{tag}缓存已清理（{} ms），开始加载页面，图片将重新拉取",
                started.elapsed().as_millis()
            ),
        ),
        Err(_) => crate::diag::log("web", &format!("{tag}清理页面缓存等待被中断，继续打开页面")),
    }
}

/// 浏览器身份的归属
///
/// 一个窗口用哪份浏览器身份，决定它读到的 cookie / localStorage / 缓存。
#[derive(Clone, Copy)]
pub(super) enum Profile<'a> {
    /// 短时窗口：可丢弃的临时身份，凭据靠进页前注入（学习通的验证码用）
    Scratch(&'a str),
    /// 青签账号级的自由浏览器：已登录用账号目录，未登录退化为无痕
    Account,
    /// 无痕：未登录青签时用，退出即丢弃（下次启动清空）
    Incognito(&'a str),
}

impl Profile<'_> {
    /// 身份目录；需要时创建
    fn dir(&self) -> Result<std::path::PathBuf> {
        let dir = match self {
            Profile::Scratch(purpose) => crate::paths::webview_scratch(purpose)?,
            Profile::Account => match crate::paths::current_account_opt()? {
                Some(id) => crate::paths::browser_profile(id)?,
                None => crate::paths::incognito()?,
            },
            Profile::Incognito(tag) => crate::paths::incognito()?.join(tag),
        };
        std::fs::create_dir_all(&dir)
            .map_err(|e| AppError::Platform(format!("创建浏览器身份目录失败: {e}")))?;
        Ok(dir)
    }
}

pub(super) fn build_window(
    app: &AppHandle,
    label: &str,
    with_done_button: bool,
    with_geolocation: bool,
    profile: Profile,
    extra_init: Option<String>,
) -> Result<WebviewWindow> {
    let profile_dir = profile.dir()?;
    if let Some(old) = app.get_webview_window(label) {
        let _ = old.close();
        // 关窗是异步的：紧接着在主线程上重建同 label 的 webview，会撞上
        // `a webview with label ... already exists`（入口 7 在浏览器窗口已经
        // 开着的时候点「进入答题」就是这么炸的）。这里等它真的消失，
        // 实在等不到就复用现成的窗口——导航由调用方完成。
        let deadline = Instant::now() + Duration::from_millis(1500);
        while app.get_webview_window(label).is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        if let Some(kept) = app.get_webview_window(label) {
            crate::diag::log("web", &format!("{label} 重建超时，复用现有窗口"));
            return Ok(kept);
        }
    }
    let geo = if with_geolocation {
        Some(mock_geo_script(app))
    } else {
        None
    };
    let page_app = app.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let app2 = app.clone();
    let label2 = label.to_string();
    let nav_app = app.clone();
    let nav_label = label.to_string();
    let cap_label = label.to_string();
    app.run_on_main_thread(move || {
        let blank = "about:blank".parse().unwrap();
        let mut builder = WebviewWindowBuilder::new(&app2, label2, WebviewUrl::External(blank))
            .title("青签 · 网页")
            .inner_size(480.0, 840.0)
            // 同上：这份窗口也用自己的浏览器身份，不碰共享存储
            .data_directory(profile_dir.clone())
            // 独立身份目录 = 独立 WebView2 环境 = 独立浏览器进程：调试端口必须
            // 各自声明，端口 0 = 系统分配，实际端口写在该目录 DevToolsActivePort。
            .additional_browser_args(&crate::platform::browser_args_with_debug_port(0))
            .on_new_window(move |url, _features| {
                if let Some(window) = nav_app.get_webview_window(&nav_label) {
                    let _ = window.navigate(url);
                }
                tauri::webview::NewWindowResponse::Deny
            });
        // 视频直通要一个本机解析口：这层窗口（地址栏浏览/站内跳转）也可能落到
        // 腾讯视频页，所以这里也备着，落不到就不注入。
        let txvip_port = crate::txvip::ensure_server(app2.clone()).ok();
        if with_done_button || with_geolocation || txvip_port.is_some() {
            builder = builder.on_page_load(move |window, payload| {
                if payload.event() != tauri::webview::PageLoadEvent::Finished {
                    return;
                }
                if with_done_button {
                    let _ = window.eval(INJECT_BUTTON_JS);
                }
                if with_geolocation {
                    let _ = window.eval(&mock_geo_update_script(&page_app));
                }
                if let Some(port) = txvip_port {
                    if crate::txvip::should_handle(payload.url().as_str()) {
                        let (hls_js, ui_js) = crate::txvip::init_scripts(port);
                        if window.eval(hls_js).is_ok() {
                            let _ = window.eval(&ui_js);
                        }
                    }
                }
            });
        }
        if let Some(script) = geo {
            builder = builder.initialization_script(script);
        }
        if let Some(face) = crate::facecam::init_script(&app2, "") {
            // 同上：入口 6 的浏览器窗口/登录窗口也可能承载刷脸弹窗，子 frame 一起注入
            builder = builder.initialization_script_for_all_frames(face);
        }
        if let Some(js) = extra_init {
            builder = builder.initialization_script(js);
        }
        let built = builder.build();
        let _ = tx.send(built.map_err(|e| e.to_string()));
    })
    .map_err(|e| AppError::Platform(format!("创建网页窗口失败: {e}")))?;
    rx.recv()
        .map_err(|e| AppError::Platform(format!("读取网页窗口结果失败: {e}")))?
        .map_err(|e| AppError::Platform(format!("创建网页窗口失败: {e}")))
        .map(|built| {
            let watch_app = app.clone();
            let _ = std::thread::Builder::new()
                .name("q-page-cap".into())
                .spawn(move || {
                    if let Some(wv) = watch_app.get_webview(&cap_label) {
                        crate::capture::attach(&wv, &cap_label);
                    }
                });
            built
        })
}

pub(super) fn window_alive(app: &AppHandle, label: &str) -> bool {
    app.get_webview_window(label).is_some()
}

pub(super) fn parse_url(url: &str) -> Result<tauri::Url> {
    url.parse::<tauri::Url>()
        .map_err(|e| AppError::Platform(format!("网页地址无效: {e}")))
}

pub(super) fn format_cookies(list: &[tauri::webview::cookie::Cookie<'static>]) -> String {
    list.iter()
        .map(|c| format!("{}={}", c.name(), c.value()))
        .collect::<Vec<_>>()
        .join("; ")
}

/// 能把 WebView2 的 COM 控制器交给回调的对象：顶层窗口与多标签里的子 webview 都行。
pub(super) trait RawWebview {
    fn with_platform_webview(&self, f: Box<dyn FnOnce(PlatformWebview) + Send>) -> Result<()>;
}

impl RawWebview for WebviewWindow {
    fn with_platform_webview(&self, f: Box<dyn FnOnce(PlatformWebview) + Send>) -> Result<()> {
        self.with_webview(f)
            .map_err(|e| AppError::Platform(format!("网页窗口不可用: {e}")))
    }
}

impl RawWebview for Webview<Wry> {
    fn with_platform_webview(&self, f: Box<dyn FnOnce(PlatformWebview) + Send>) -> Result<()> {
        self.with_webview(f)
            .map_err(|e| AppError::Platform(format!("网页标签不可用: {e}")))
    }
}

pub(super) fn inject_cookies<H: RawWebview + ?Sized>(
    webview: &H,
    url: &str,
    cookies: &str,
) -> Result<()> {
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX;
    use windows::core::Interface;

    let host = url
        .parse::<tauri::Url>()
        .map_err(|e| AppError::Platform(format!("网页地址无效: {e}")))?
        .host_str()
        .ok_or_else(|| AppError::Platform("网页地址缺少域名".into()))?
        .to_string();
    let domain = if host.contains("chaoxing.com") {
        ".chaoxing.com".to_string()
    } else if host.ends_with("rencaiya.vip") {
        // 人才呀人工登录写下的是 `.rencaiya.vip` 域级 token（覆盖 sso/ims 等
        // 全部子域）。只写 ims 主机级 cookie 时，页面启动后会被打回
        // sso.rencaiya.vip 登录页，所以这里按站点真实的 cookie 形状写
        ".rencaiya.vip".to_string()
    } else {
        host
    };
    let secure = url.starts_with("https://");
    use webview2_com::take_pwstr;

    let pairs: Vec<(String, String)> = cookies
        .split(';')
        .filter_map(|part| {
            let part = part.trim();
            if part.is_empty() {
                return None;
            }
            let (k, v) = part.split_once('=')?;
            Some((k.trim().to_string(), v.trim().to_string()))
        })
        .collect();
    if pairs.is_empty() {
        return Err(AppError::Platform("没有可用的登录信息".into()));
    }

    let (tx, rx) = std::sync::mpsc::channel();
    let url_owned = url.to_string();
    webview.with_platform_webview(Box::new(move |wv| {
            let result = (|| -> std::result::Result<(), String> {
                let core = unsafe { wv.controller().CoreWebView2() }.map_err(|e| e.to_string())?;
                let core2 = core
                    .cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_2>()
                    .map_err(|e| e.to_string())?;
                let manager = unsafe { core2.CookieManager() }.map_err(|e| e.to_string())?;
                let uri = windows::core::HSTRING::from(url_owned.as_str());
                // 先删后写，而且删除必须走"枚举 + 逐颗删"：同名 cookie 可能
                // 以不同 domain 属性共存（host-only 与 .rencaiya.vip 域级），
                // AddOrUpdateCookie 只更新同域属性的那颗，DeleteCookies 实测
                // 删不到域级持久 cookie——两颗并存时站点读到旧账号（实测：
                // 注入 92568 的 token，站点仍显示 92617，因为旧域级 cookie
                // 还活着）。GetCookies 按 cookie 匹配规则把域级的也带出来，
                // 在完成回调里逐颗 DeleteCookie，快照里没有新写入的那颗，
                // 时序上不会误删。
                let names: Vec<String> = pairs.iter().map(|(n, _)| n.clone()).collect();
                let manager_for_delete = manager.clone();
                let handler =
                    webview2_com::GetCookiesCompletedHandler::create(Box::new(
                        move |hr, list| {
                            if hr.is_err() {
                                return Ok(());
                            }
                            let Some(list) = list else { return Ok(()) };
                            let mut count = 0u32;
                            unsafe { list.Count(&mut count) }.ok();
                            for i in 0..count {
                                let Ok(cookie) = (unsafe { list.GetValueAtIndex(i) }) else {
                                    continue;
                                };
                                let mut pw = windows::core::PWSTR::null();
                                if unsafe { cookie.Name(&mut pw) }.is_err() {
                                    continue;
                                }
                                let cname = take_pwstr(pw);
                                if names.iter().any(|n| n == &cname) {
                                    unsafe { manager_for_delete.DeleteCookie(&cookie) }.ok();
                                }
                            }
                            Ok(())
                        },
                    ));
                unsafe { manager.GetCookies(&uri, &handler) }.map_err(|e| e.to_string())?;
                for (name, value) in pairs {
                    let name = windows::core::HSTRING::from(name.as_str());
                    let value = windows::core::HSTRING::from(value.as_str());
                    let domain = windows::core::HSTRING::from(domain.as_str());
                    let path = windows::core::HSTRING::from("/");
                    unsafe { manager.DeleteCookies(&uri, &name) }.ok();
                    let cookie = unsafe { manager.CreateCookie(&name, &value, &domain, &path) }
                        .map_err(|e| e.to_string())?;
                    unsafe {
                        cookie.SetIsHttpOnly(true).map_err(|e| e.to_string())?;
                        cookie.SetIsSecure(secure).ok();
                        cookie
                            .SetSameSite(COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX)
                            .map_err(|e| e.to_string())?;
                    }
                    unsafe { manager.AddOrUpdateCookie(&cookie) }.map_err(|e| e.to_string())?;
                }
                Ok(())
            })();
            let _ = tx.send(result);
        }))?;

    rx.recv()
        .map_err(|e| AppError::Platform(format!("读取登录信息结果失败: {e}")))?
        .map_err(|e| AppError::Platform(format!("写入登录信息失败: {e}")))
}
