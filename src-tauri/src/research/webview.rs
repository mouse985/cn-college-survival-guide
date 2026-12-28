//! 科研工作台的内嵌浏览器：把子 webview 挂到主窗口的工具区区域。
//!
//! 与内置浏览器（`browser.rs`）同一机制（`add_child` + `hide/show`），区别是：
//! - 挂在**主窗口**上，地址栏由前端 React 绘制，这里只管 webview 本体；
//! - 导航统一走 `eval`（location/history），对任意远程页面可用；
//! - URL 变化经 `on_page_load` 事件推给前端同步地址栏。
//!
//! webview 是悬浮在 React 之上的原生控件：前端用 ResizeObserver 量出工具区
//! 的物理像素矩形传进来（attach/bounds），切走 tab 或折叠时 hide，避免遮挡
//! 对话内容。

use crate::error::{AppError, Result};
use tauri::{AppHandle, Emitter, Manager, Position, Rect, Size, WebviewBuilder, WebviewUrl};

/// 子 webview 标签；同时只允许一个（工具区单 tab）
const LABEL: &str = "research-web";

fn main_window(app: &AppHandle) -> Result<tauri::Window> {
    app.get_window("main")
        .ok_or_else(|| AppError::Platform("主窗口不存在".into()))
}

/// 挂载或就位：已挂载则只更新矩形并显示；否则创建子 webview（初始 about:blank）
pub fn attach(app: &AppHandle, x: i32, y: i32, w: i32, h: i32) -> Result<()> {
    let win = main_window(app)?;
    if let Some(wv) = win.get_webview(LABEL) {
        set_bounds_of(&wv, x, y, w, h)?;
        let _ = wv.show();
        return Ok(());
    }
    let app2 = app.clone();
    // 内嵌浏览器属于青签账号：它读到的 cookie 只属于当前账号
    let profile = crate::paths::research_dir(crate::paths::current_account()?)?.join("webview");
    std::fs::create_dir_all(&profile)
        .map_err(|e| AppError::Platform(format!("创建科研浏览身份失败: {e}")))?;
    let builder = WebviewBuilder::new(LABEL, WebviewUrl::External(
        "about:blank".parse().map_err(|e| AppError::Platform(format!("URL 解析失败: {e}")))?,
    ))
    .data_directory(profile)
    // 独立身份目录 = 独立 WebView2 环境：调试端口必须显式声明（0 = 动态，
    // 实际端口写在该目录 DevToolsActivePort 文件），否则会去抢默认环境的
    // 9222 失败，对外部 CDP 整体不可见。
    .additional_browser_args(&crate::platform::browser_args_with_debug_port(0))
    // 导航完成后把最终 URL 推给前端同步地址栏
    .on_page_load(move |_wv, payload| {
        if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished) {
            let _ = app2.emit("research-web-url", payload.url().to_string());
        }
    });
    win.add_child(builder, Position::Physical((x.max(0), y.max(0)).into()), Size::Physical((w.max(1), h.max(1)).into()))
        .map_err(|e| AppError::Platform(format!("内嵌浏览器创建失败: {e}")))?;
    attach_capture(app);
    Ok(())
}

/// 给内嵌浏览器挂抓包订阅（capture::attach 内部自会去重与起线程）
fn attach_capture(app: &AppHandle) {
    let win = match main_window(app) {
        Ok(w) => w,
        Err(_) => return,
    };
    let Some(wv) = win.get_webview(LABEL) else { return };
    let wv = wv.clone();
    // capture::attach 要求非主线程调用（with_webview 要投递回主线程），丢线程里做
    let _ = std::thread::Builder::new()
        .name("q-research-cap".into())
        .spawn(move || crate::capture::attach(&wv, wv.label()));
}

/// 抓包开关：开启时建日志文件并挂订阅，关闭即停（照内置浏览器 ◉ 按钮的语义）
pub fn capture_toggle(app: &AppHandle, on: bool) -> Result<()> {
    if on {
        crate::capture::enable(app)?;
        attach_capture(app);
    } else {
        crate::capture::disable();
    }
    Ok(())
}

/// 在内嵌浏览器里打开抓包日志查看页（照内置浏览器 ▤ 按钮的语义）。
/// 查看页由内置浏览器的本地工具栏服务提供（/capture + /api/capture/tail），
/// 这里确保服务已起、把自排除端口告诉 capture，再导航过去。
pub fn capture_open(app: &AppHandle) -> Result<()> {
    let port = crate::browser::ensure_ui_server(app.clone())?;
    crate::capture::set_self_port(port);
    navigate(app, &format!("http://127.0.0.1:{port}/capture"))
}

/// 更新矩形（前端 ResizeObserver 跟随布局变化时调用）
pub fn bounds(app: &AppHandle, x: i32, y: i32, w: i32, h: i32) -> Result<()> {
    let win = main_window(app)?;
    let Some(wv) = win.get_webview(LABEL) else { return Ok(()) };
    set_bounds_of(&wv, x, y, w, h)
}

fn set_bounds_of(wv: &tauri::Webview, x: i32, y: i32, w: i32, h: i32) -> Result<()> {
    wv.set_bounds(Rect {
        position: Position::Physical((x.max(0), y.max(0)).into()),
        size: Size::Physical((w.max(1), h.max(1)).into()),
    })
    .map_err(|e| AppError::Platform(format!("调整内嵌浏览器位置失败: {e}")))
}

/// 切走 tab / 折叠工具区时隐藏（保留 webview 与当前页面，回来即恢复）
pub fn hide(app: &AppHandle) -> Result<()> {
    let win = main_window(app)?;
    if let Some(wv) = win.get_webview(LABEL) {
        let _ = wv.hide();
    }
    Ok(())
}

/// 彻底移除子 webview（关闭对话页时）
pub fn detach(app: &AppHandle) -> Result<()> {
    let win = main_window(app)?;
    if let Some(wv) = win.get_webview(LABEL) {
        wv.close().map_err(|e| AppError::Platform(format!("移除内嵌浏览器失败: {e}")))?;
    }
    Ok(())
}

/// 在子 webview 里执行 JS（前进/后退/刷新走 history/location）
fn eval_js(app: &AppHandle, js: &str) -> Result<()> {
    let win = main_window(app)?;
    let Some(wv) = win.get_webview(LABEL) else {
        return Err(AppError::Platform("内嵌浏览器尚未挂载".into()));
    };
    wv.eval(js).map_err(|e| AppError::Platform(format!("导航失败: {e}")))
}

pub fn navigate(app: &AppHandle, url: &str) -> Result<()> {
    let target = normalize_url(url)?;
    let parsed = target
        .parse::<tauri::Url>()
        .map_err(|e| AppError::Api(format!("网址无效：{e}")))?;
    let win = main_window(app)?;
    let Some(wv) = win.get_webview(LABEL) else {
        return Err(AppError::Platform("内嵌浏览器尚未挂载".into()));
    };
    #[cfg(target_os = "windows")]
    {
        // 本命令跑在主线程，不能在这里直接 with_webview（会等自己而死锁）。
        // 交给独立线程：先装桌面 Edge 身份（UA-CH 桌面品牌 + 隐藏 chrome.webview），
        // 成功或降级后再导航。串行锁保证用户快速连点地址栏时导航顺序不乱。
        let worker_wv = wv.clone();
        let worker_url = parsed;
        let label = wv.label().to_string();
        std::thread::Builder::new()
            .name("q-research-edge".into())
            .spawn(move || {
                let _serial = NAV_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
                if let Err(e) = crate::webview_identity::apply_edge_desktop(&worker_wv) {
                    crate::diag::log(
                        "web",
                        &format!("[{label}] 安装桌面 Edge 身份失败，继续以原生环境导航：{e}"),
                    );
                }
                if let Err(e) = worker_wv.navigate(worker_url) {
                    crate::diag::log("web", &format!("[{label}] 打开网页失败：{e}"));
                }
            })
            .map_err(|e| AppError::Platform(format!("调度内嵌浏览器导航失败: {e}")))?;
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        wv.navigate(parsed)
            .map_err(|e| AppError::Platform(format!("导航失败: {e}")))
    }
}

/// 科研内嵌浏览器的导航串行锁：每个导航线程按序完成「装身份 → 导航」。
#[cfg(target_os = "windows")]
static NAV_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn back(app: &AppHandle) -> Result<()> {
    eval_js(app, "history.back()")
}

pub fn forward(app: &AppHandle) -> Result<()> {
    eval_js(app, "history.forward()")
}

pub fn reload(app: &AppHandle) -> Result<()> {
    eval_js(app, "location.reload()")
}

/// URL/搜索词归一化：与内置浏览器同一套语义（缺 scheme 则按搜索引擎处理）
fn normalize_url(input: &str) -> Result<String> {
    let text = input.trim();
    if text.is_empty() {
        return Err(AppError::Api("请输入网址或搜索词".into()));
    }
    // 青签别名：回主窗口对应平台（与内置浏览器地址栏一致）
    for (alias, route) in [("qq学习通", "accounts"), ("qq博思", "rencaiya"), ("qq人才呀", "rencaiya")] {
        if text == alias {
            let _ = route;
            return Err(AppError::Api("工作台内嵌浏览器暂不支持青签别名跳转，请输入完整网址或搜索词".into()));
        }
    }
    let looks_like_url = text.starts_with("http://")
        || text.starts_with("https://")
        || text.starts_with("about:")
        || (text.contains('.') && !text.contains(' '));
    if looks_like_url {
        if text.starts_with("http") || text.starts_with("about:") {
            return Ok(text.to_string());
        }
        return Ok(format!("https://{text}"));
    }
    // 搜索词 → 必应（中文场景稳定可用）
    Ok(format!("https://www.bing.com/search?q={}", urlencoding::encode(text)))
}
