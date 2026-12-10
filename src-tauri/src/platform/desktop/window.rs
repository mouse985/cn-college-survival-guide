//! Windows 端网页窗口：创建、缓存清理与 Cookie 注入。
//!
//! 认证/考试窗口与普通浏览窗口共用这里的构建逻辑，差异只通过参数表达。

use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::error::{AppError, Result};
use crate::platform::DESKTOP_UA;

use super::adblock::install_ad_block;
use super::geo::{mock_geo_script, mock_geo_update_script};
use super::nav::install_navigation_guard;
use super::page::{watch_page_marks, PAGE_GUARD};
use super::scripts::{
    BROWSER_BAR_JS, DESKTOP_UA_JS, INJECT_BOOT_JS, INJECT_BUTTON_JS,
};

pub const CERT_WINDOW: &str = "platform-web-cert";
pub const BROWSER_WINDOW: &str = "platform-web-browser";

/// 公告/协议链接用的独立浏览窗口（无工具栏）
pub const BROWSE_WINDOW: &str = "platform-web-browse";
pub(super) const INJECTED_WINDOWS: &[&str] = &[CERT_WINDOW, BROWSER_WINDOW];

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

/// 导航前的「拉取进度」面板
///
/// 它的作用不是装饰，而是**提供证据**：缓存到底有没有被清掉、图片到底有没有
/// 重新走网络，只看日志说不清（日志只能说「我发了清理指令」）。这里用
/// Resource Timing 区分两种加载：
///
/// - `transferSize > 0`：确实是本次从网络取回的；
/// - `transferSize === 0` 且有 `decodedBodySize`：命中内存/磁盘缓存，没走网络。
///
/// 面板直接把这些数字显示在页面上，谁打开页面都能看到，不用去翻日志。
pub(super) fn cache_banner_js(account: &str) -> String {
    let who: String = account
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    format!(
        r#"(() => {{
  if (window.__qqCacheBanner) return;
  window.__qqCacheBanner = true;

  const WHO = {who:?};
  const stat = () => {{
    let net = 0, cached = 0, bytes = 0, imgs = 0, imgNet = 0;
    let list = [];
    try {{ list = performance.getEntriesByType("resource") || []; }} catch (e) {{}}
    for (const e of list) {{
      const size = e.transferSize || 0;
      const isImg = (e.initiatorType === "img") || /\.(png|jpe?g|webp|gif|svg)(\?|$)/i.test(e.name || "");
      if (isImg) imgs++;
      if (size > 0) {{ net++; bytes += size; if (isImg) imgNet++; }}
      else if ((e.decodedBodySize || 0) > 0) {{ cached++; }}
    }}
    return {{ net, cached, bytes, imgs, imgNet }};
  }};
  const mb = (n) => (n / 1048576).toFixed(n > 1048576 ? 1 : 2) + " MB";

  const paint = (el) => {{
    const s = stat();
    const line1 = WHO ? "青签 · 账号 " + WHO + "：正在重新拉取页面资源" : "青签：正在重新拉取页面资源";
    el.textContent = line1 + " · 网络 " + s.net + " 项（" + mb(s.bytes) + "） · 缓存命中 " + s.cached + " 项";
  }};

  const show = () => {{
    if (!document.body) return;
    const el = document.createElement("div");
    el.style.cssText = "position:fixed;left:50%;top:10px;transform:translateX(-50%);z-index:2147483647;padding:6px 14px;border-radius:999px;background:rgba(20,20,20,.86);color:#fff;font:13px/1.6 -apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif;box-shadow:0 4px 16px rgba(0,0,0,.25);pointer-events:none;transition:opacity .3s;white-space:nowrap";
    paint(el);
    document.body.appendChild(el);
    const timer = setInterval(() => paint(el), 300);
    // load 之后再稳 1.2 秒，把最终数字亮出来，然后淡出
    const finish = (delay) => setTimeout(() => {{
      clearInterval(timer);
      const s = stat();
      el.textContent = (WHO ? "账号 " + WHO + " · " : "") +
        "已重拉 " + s.net + " 项（" + mb(s.bytes) + "），图片走网络 " + s.imgNet + "/" + s.imgs + " 张";
      setTimeout(() => {{ el.style.opacity = "0"; setTimeout(() => el.remove(), 350); }}, delay);
    }}, 200);
    if (document.readyState === "complete") finish(1200);
    else addEventListener("load", () => finish(1200), {{ once: true }});
    // 页面迟迟不 load（长连接/大图）也不能一直挂着：15 秒强制收尾
    setTimeout(() => finish(0), 15000);
  }};

  if (document.body) show();
  else addEventListener("DOMContentLoaded", show, {{ once: true }});
}})();"#
    )
}

pub(super) fn build_injected_window(
    app: &AppHandle,
    label: &str,
    title: &str,
    width: f64,
    height: f64,
    with_bar: bool,
    with_geolocation: bool,
    with_guard: bool,
    spoof_ua: bool,
    account: &str,
    // 开着就意味着这个窗口要接管腾讯视频播放页：注入 hls.js 与覆盖层，
    // 并把播放地址指向本机回环代理（解析与分片下载都在 Rust 侧做，见 crate::txvip）
    txvip_port: Option<u16>,
) -> Result<WebviewWindow> {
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
    // run_on_main_thread 的闭包要求 'static：account 是借用，先转成 String 再捕获
    let account = account.to_string();
    let app2 = app.clone();
    let label2 = label.to_string();
    let title = title.to_string();
    let nav_app = app.clone();
    let nav_label = label.to_string();
    app.run_on_main_thread(move || {
        let blank = "about:blank".parse().unwrap();
        // 防失焦守卫只给认证/考试窗口：它会摘掉页面的 visibilitychange / blur，
        // 并且每 800ms 遍历一遍全部监听器。普通浏览（尤其是视频页）不需要这层，
        // 装上反而会让播放器收不到可见性事件、页面事件注册也一直走代理函数。
        let boot = if with_guard {
            INJECT_BOOT_JS.to_string()
        } else {
            format!("window.__qqNoGuard = true;\n{INJECT_BOOT_JS}")
        };
        let mut builder = WebviewWindowBuilder::new(&app2, label2, WebviewUrl::External(blank))
            .title(title)
            .inner_size(width, height)
            .on_new_window(move |url, _features| {
                if PAGE_GUARD.load(std::sync::atomic::Ordering::SeqCst) {
                    crate::diag::log("web", "答题中，忽略新窗口跳转");
                    return tauri::webview::NewWindowResponse::Deny;
                }
                if let Some(window) = nav_app.get_webview_window(&nav_label) {
                    let _ = window.navigate(url);
                }
                tauri::webview::NewWindowResponse::Deny
            });
        // 伪装 UA 只给认证/考试窗口。内置浏览器保留 WebView2 真实的 Edg/157：
        // 只改 UA 字符串并不会同步改 HTTP 的 Sec-CH-UA 客户端提示，服务端会同时
        // 看到「Chrome/131」和「Edge/157」两套身份，视频站据此拒绝签发播放地址；
        // 脚本里再替换 navigator.userAgentData 还会把 getHighEntropyValues 弄丢。
        if spoof_ua {
            builder = builder
                .user_agent(DESKTOP_UA)
                .initialization_script(DESKTOP_UA_JS);
        }
        builder = builder.initialization_script(boot);
        let log_account = account.clone();
        let has_geo = geo.is_some();
        if let Some(script) = geo {
            builder = builder.initialization_script(script);
        }
        let load_app = page_app.clone();
        // 一个窗口只能挂一个 page_load 回调：定位刷新、日志、视频直通兜底注入都在
        // 这里合并，分开设会互相覆盖（后设的把先设的顶掉）。
        builder = builder.on_page_load(move |window, payload| {
            if payload.event() != tauri::webview::PageLoadEvent::Finished {
                return;
            }
            if has_geo {
                let _ = window.eval(&mock_geo_update_script(&load_app));
            }
            if !log_account.is_empty() {
                crate::diag::log(
                    "web",
                    &format!("账号 {log_account}：页面加载完成，首屏资源已重新拉取"),
                );
            }
            // 视频直通兜底：内置浏览器也可能从地址栏、站内跳转、browse() 落到视频页，
            // 那些路径没注册 initialization_script。脚本自带
            // `if (window.__txvipBoot) return` 守卫，重复执行无害。
            if let Some(port) = txvip_port {
                if crate::txvip::should_handle(payload.url().as_str()) {
                    let (hls_js, ui_js) = crate::txvip::init_scripts(port);
                    if window.eval(hls_js).is_ok() {
                        let _ = window.eval(&ui_js);
                    }
                }
            }
        });
        if let Some(face) = crate::facecam::init_script(&app2, &account) {
            // 必须覆盖所有 frame：部分设备上刷脸弹窗跑在子 frame 里，
            // 只注入主 frame 时子 frame 仍会去要真摄像头
            builder = builder.initialization_script_for_all_frames(face);
        }
        if !account.is_empty() {
            builder = builder.initialization_script(cache_banner_js(&account));
        }
        if with_bar {
            builder = builder.initialization_script(BROWSER_BAR_JS);
        }
        if let Some(port) = txvip_port {
            // hls.min.js 必须先注册：UI 脚本在它的下一个 initialization_script 里
            // 直接取 window.Hls。两者都在 document_start 执行，早于页面自己的脚本
            let (hls_js, ui_js) = crate::txvip::init_scripts(port);
            builder = builder
                .initialization_script(hls_js)
                .initialization_script(ui_js);
        }
        let built = builder.build();
        let _ = tx.send(built.map_err(|e| e.to_string()));
    })
    .map_err(|e| AppError::Platform(format!("创建网页窗口失败: {e}")))?;
    let window = rx
        .recv()
        .map_err(|e| AppError::Platform(format!("读取网页窗口结果失败: {e}")))?
        .map_err(|e| AppError::Platform(format!("创建网页窗口失败: {e}")))?;
    install_ad_block(&window)?;
    install_navigation_guard(&window)?;
    watch_page_marks(app.clone());
    Ok(window)
}

pub(super) fn build_window(
    app: &AppHandle,
    label: &str,
    with_done_button: bool,
    with_geolocation: bool,
) -> Result<WebviewWindow> {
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
    app.run_on_main_thread(move || {
        let blank = "about:blank".parse().unwrap();
        let mut builder = WebviewWindowBuilder::new(&app2, label2, WebviewUrl::External(blank))
            .title("青签 · 网页")
            .inner_size(480.0, 840.0)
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
        let built = builder.build();
        let _ = tx.send(built.map_err(|e| e.to_string()));
    })
    .map_err(|e| AppError::Platform(format!("创建网页窗口失败: {e}")))?;
    rx.recv()
        .map_err(|e| AppError::Platform(format!("读取网页窗口结果失败: {e}")))?
        .map_err(|e| AppError::Platform(format!("创建网页窗口失败: {e}")))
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

pub(super) fn inject_cookies(window: &WebviewWindow, url: &str, cookies: &str) -> Result<()> {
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
    } else {
        host
    };
    let secure = url.starts_with("https://");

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
    window
        .with_webview(move |wv| {
            let result = (|| -> std::result::Result<(), String> {
                let core = unsafe { wv.controller().CoreWebView2() }.map_err(|e| e.to_string())?;
                let core2 = core
                    .cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_2>()
                    .map_err(|e| e.to_string())?;
                let manager = unsafe { core2.CookieManager() }.map_err(|e| e.to_string())?;
                for (name, value) in pairs {
                    let name = windows::core::HSTRING::from(name.as_str());
                    let value = windows::core::HSTRING::from(value.as_str());
                    let domain = windows::core::HSTRING::from(domain.as_str());
                    let path = windows::core::HSTRING::from("/");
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
        })
        .map_err(|e| AppError::Platform(format!("写入登录信息失败: {e}")))?;

    rx.recv()
        .map_err(|e| AppError::Platform(format!("读取登录信息结果失败: {e}")))?
        .map_err(|e| AppError::Platform(format!("写入登录信息失败: {e}")))
}
