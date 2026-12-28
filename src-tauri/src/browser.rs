//! 内置多标签浏览器。
//!
//! 结构：一个原生窗口（无自带 webview）+ 顶层工具栏 webview + 每个标签一个内容 webview。
//! 工具栏是本地 http 页面（127.0.0.1 随机端口），靠同源 fetch 发指令，绕开 IPC 与
//! capability 配置；工具栏不遮挡页面，它自己占顶部 68 逻辑像素。
//!
//! 为什么不用页面内注入的浮动地址栏：那个是 `position:fixed` 覆盖层，会压住站点
//! 自己的头部（腾讯视频顶栏、播放器控制条），用户点到按钮就等于点在网页元素上。

use crate::error::{AppError, Result};
use base64::Engine as _;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Mutex, OnceLock};
use tauri::{
    webview::WebviewBuilder, AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize,
    Webview, WebviewUrl, WebviewWindowBuilder, Window, WindowBuilder, WindowEvent, Wry,
};

/// 工具栏逻辑高度：标签条 30 + 地址栏 38
pub(crate) const BAR_H: f64 = 68.0;
const SHELL_LABEL: &str = "q-browser";
const SHELL_TITLE: &str = "青签 · 浏览器";
const UI_LABEL: &str = "q-browser-ui";
const UI_HTML: &str = include_str!("../assets/bar.html");
const PLAYER_HTML: &str = include_str!("../assets/player.html");
const HLS_JS: &str = include_str!("../assets/hls.min.js");
const CAPTURE_HTML: &str = include_str!("../assets/capture.html");

fn b64u(s: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s.as_bytes())
}

struct Tab {
    label: String,
    webview: Webview<Wry>,
    url: String,
    title: String,
}

struct Ctx {
    window: Window<Wry>,
    tabs: Vec<Tab>,
    active: usize,
    seq: u64,
    /// 工具栏自己的端口
    port: u16,
    /// 腾讯视频直通代理的端口（txvip 那个服务，路由 /j /m /s /e）
    tx_port: u16,
    /// 哔哩哔哩番剧直通代理的端口（bilivip 服务，路由 /bj /bm /bo）
    bili_port: u16,
    /// 这些标签共用的浏览器身份目录（WebView2 的 user data 目录）
    ///
    /// 内置浏览器不绑定某个平台账号，所以整窗共用一份：已登录青签用账号级身份，
    /// 未登录用无痕目录。
    profile: std::path::PathBuf,
}

static CTX: OnceLock<Mutex<Option<Ctx>>> = OnceLock::new();
static PORT: OnceLock<u16> = OnceLock::new();

fn ctx() -> &'static Mutex<Option<Ctx>> {
    CTX.get_or_init(|| Mutex::new(None))
}

/// 内置浏览器用的浏览器身份目录
///
/// 已登录青签 → 该账号自己的浏览身份；未登录 → 无痕目录（退出即弃）。
/// 无痕目录在启动时被整体清空，见 `paths::init`。
fn profile_dir() -> Result<std::path::PathBuf> {
    let dir = match crate::paths::current_account_opt()? {
        Some(id) => crate::paths::browser_profile(id)?,
        None => crate::paths::incognito()?,
    };
    std::fs::create_dir_all(&dir)
        .map_err(|e| AppError::Platform(format!("创建浏览器身份目录失败：{e}")))?;
    Ok(dir)
}

/// 把地址栏文本变 URL：带协议原样；无空格且含点补 https；其余当必应搜索词
fn normalize(raw: &str) -> String {
    let text = raw.trim();
    if text.is_empty() {
        return "https://www.bing.com/".into();
    }
    if text.starts_with("http://") || text.starts_with("https://") {
        return text.to_string();
    }
    if !text.contains(char::is_whitespace) && text.contains('.') {
        return format!("https://{text}");
    }
    format!(
        "https://www.bing.com/search?q={}",
        urlencoding::encode(text)
    )
}

/// 地址栏本地导航：输入关键字不开网页，直接回主窗口对应平台的账号卡片页。
fn app_alias(raw: &str) -> Option<&'static str> {
    let key: String = raw
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase();
    match key.as_str() {
        "qq学习通" => Some("chaoxing"),
        "qq博思" | "qq人才呀" => Some("rencaiya"),
        _ => None,
    }
}

/// 把主窗口叫到前台，并通知前端切到该平台的账号列表。
fn jump_to_accounts(app: &AppHandle, platform: &str) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
    if let Err(e) = app.emit_to("main", "app://platform", platform) {
        eprintln!("[q-browser] 平台跳转事件发送失败: {e}");
    }
}

fn parse_http(raw: &str) -> Result<tauri::Url> {
    let full = normalize(raw);
    full.parse::<tauri::Url>()
        .map_err(|e| AppError::Platform(format!("地址不合法：{full} ({e})")))
}

/// 一个标签的打开参数（认证考试 / 学习通考试直达用）
///
/// 默认标签用窗口自己的浏览身份；这两类页面要的是「某个平台账号的身份」或
/// 「一次性临时身份 + 进页前注入整套 cookie」，所以这里把差异显式传进来。
pub struct TabSpec<'a> {
    pub url: &'a str,
    /// 覆盖窗口默认身份：认证页用平台账号节点身份，考试直达用一次性临时身份
    pub profile: Option<std::path::PathBuf>,
    /// 进页前注入的登录态。有它就先停在 about:blank，写完 cookie 再导航
    pub cookies: Option<&'a str>,
    /// 所有 frame 都要跑的启动脚本（人才呀认证页的刷脸注入）
    pub all_frames: Option<String>,
}

/// 打开一个标签页；窗口已在就复用它
pub fn open(app: &AppHandle, raw: &str) -> Result<()> {
    open_tab(
        app,
        TabSpec {
            url: raw,
            profile: None,
            cookies: None,
            all_frames: None,
        },
    )
    .map(|_| ())
}

/// 打开一个标签并返回它的 label（`q-tab-N`），供调用方后续轮询/操作。
pub fn open_tab(app: &AppHandle, spec: TabSpec) -> Result<String> {
    let target = parse_http(spec.url)?;
    // 身份目录必须在建标签之前存在：WebView2 建环境时不会替我们创建
    let profile = match spec.profile {
        Some(dir) => {
            std::fs::create_dir_all(&dir)
                .map_err(|e| AppError::Platform(format!("创建浏览器身份目录失败：{e}")))?;
            Some(dir)
        }
        None => None,
    };
    let cookies = spec
        .cookies
        .map(str::to_string)
        .filter(|text| !text.trim().is_empty());

    if let Some(win) = app.get_window(SHELL_LABEL) {
        if !daemon_mode() {
            let _ = win.show();
            let _ = win.set_focus();
        }
        return add_tab_with(app, target, true, profile, cookies, spec.all_frames);
    }

    // 别开成比屏幕还大：这台机器物理屏只有 1536×864，而 Tauri 的 monitor.size()
    // 在这里报的是 1920×1080（DPI 虚化），按它算出来的窗口右侧会跑到屏幕外面，
    // 连页面右下角的悬浮按钮都看不见。干脆按物理像素给一个保守尺寸再居中。
    let mon = app.primary_monitor().ok().flatten();
    let (pw, ph) = mon
        .map(|m| (m.size().width, m.size().height))
        .unwrap_or((1536, 864));
    let phys_w = pw.min(1400);
    let phys_h = ph.min(820);

    // 守护模式窗口不可见：只作为 webview 宿主存在，DOM/JS/网络照常工作。
    // 用 visible(false) 建窗而不是建完再 hide，避免可见帧闪一下。
    let builder = WindowBuilder::new(app, SHELL_LABEL)
        .title(SHELL_TITLE)
        .inner_size(1000.0, 620.0)
        .min_inner_size(560.0, 400.0)
        .visible(!daemon_mode());
    let win = builder
        .build()
        .map_err(|e| AppError::Platform(format!("浏览器窗口起不来：{e}")))?;
    // build 之后才能用物理像素定尺寸，避免 DPI 虚化把窗口顶出屏幕
    let _ = win.set_size(PhysicalSize::new(phys_w, phys_h));
    if !daemon_mode() {
        let _ = win.center();
    }

    let port = ensure_ui_server(app.clone())?;
    // 抓包要排除工具栏自己的端口，否则查看页轮询会把自己写进日志
    crate::capture::set_self_port(port);
    // 直通播放要的是 txvip 那个服务，不是工具栏这个
    let tx_port = crate::txvip::ensure_server(app.clone())?;
    // B 站番剧走自己的一套回环代理，和腾讯互不影响
    let bili_port = crate::bilivip::ensure_server(app.clone())?;
    // 窗口默认身份永远是账号浏览身份：专用身份只作用于那一个标签，
    // 不能因为首个标签是认证页，就让之后从地址栏打开的标签也继承它的登录态
    let win_profile = profile_dir()?;
    let (win_w, _, bar_px) = window_geom(&win);

    // 工具栏自己一个 webview，固定贴顶。
    // 这里用物理像素而不是逻辑像素：窗口刚 build 出来时 scale_factor() 还没
    // 跟上显示器 DPI（返回 1.0），按逻辑尺寸换算会把 webview 放成 1.25 倍宽，
    // 右边直接溢出窗口，看上去就是「内容比窗口宽、左边穿帮」。
    let bar_url = format!("http://127.0.0.1:{port}/bar")
        .parse::<tauri::Url>()
        .map_err(|e| AppError::Platform(format!("工具栏地址：{e}")))?;
    let wv = win
        .add_child(
            WebviewBuilder::new(UI_LABEL, WebviewUrl::External(bar_url))
                .background_color(tauri::window::Color(13, 21, 18, 255)),
            PhysicalPosition::new(0, 0),
            PhysicalSize::new(win_w, bar_px),
        )
        .map_err(|e| AppError::Platform(format!("工具栏挂载失败：{e}")))?;
    let _ = wv.set_zoom(1.0);

    {
        let mut g = ctx().lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(Ctx {
            window: win.clone(),
            tabs: Vec::new(),
            active: 0,
            seq: 0,
            port,
            tx_port,
            bili_port,
            profile: win_profile,
        });
    }

    install_window_hooks(&win);
    relayout_soon(&win);
    add_tab_with(app, target, true, profile, cookies, spec.all_frames)
}

/// 在浏览器窗口里新开一个「直通播放」标签，原腾讯页面原样留着。
/// 播放页是本地的 player.html，靠 txvip 的回环代理取流，页面本身干干净净。
pub fn open_player(app: &AppHandle, page_url: &str) -> Result<()> {
    if app.get_window(SHELL_LABEL).is_none() {
        open(app, page_url)?;
    }
    let tx_port = {
        let g = ctx().lock().unwrap_or_else(|e| e.into_inner());
        g.as_ref()
            .ok_or_else(|| AppError::Platform("浏览器状态丢了".into()))?
            .tx_port
    };
    open_player_at(app, page_url, tx_port)
}

/// 同上，但流由调用方指定的回环代理端口提供（B 站用 bilivip 的端口）。
pub fn open_player_at(app: &AppHandle, page_url: &str, stream_port: u16) -> Result<()> {
    if app.get_window(SHELL_LABEL).is_none() {
        open(app, page_url)?;
    }
    let ui_port = {
        let g = ctx().lock().unwrap_or_else(|e| e.into_inner());
        let cx = g
            .as_ref()
            .ok_or_else(|| AppError::Platform("浏览器状态丢了".into()))?;
        cx.port
    };
    let url = format!(
        "http://127.0.0.1:{ui_port}/player?p={stream_port}&u={}",
        b64u(page_url)
    );
    let target = url
        .parse::<tauri::Url>()
        .map_err(|e| AppError::Platform(format!("播放页地址：{e}")))?;
    add_tab(app, target, true);
    Ok(())
}

fn install_window_hooks(win: &Window<Wry>) {
    let w = win.clone();
    win.on_window_event(move |ev| match ev {
        WindowEvent::Resized(_) => {
            // 拖拽边框时 Resized 会连发；先按当前 inner_size 立刻排一次，
            // 再等 WebView2 消化完尺寸后补一次，免得工具栏/内容停在旧尺寸上。
            layout(&w);
            let w2 = w.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(90));
                let inner = w2.clone();
                let _ = w2.run_on_main_thread(move || layout(&inner));
            });
        }
        WindowEvent::ScaleFactorChanged { .. } => {
            // 换屏幕 / 改缩放比例：物理像素与 DPR 都变了，工具栏高度要重算
            relayout_soon(&w);
        }
        WindowEvent::Destroyed => {
            let mut g = ctx().lock().unwrap_or_else(|e| e.into_inner());
            *g = None;
            // 标签名会从 0 重新排，旧记录留着会让新标签挂不上 CDP 订阅
            crate::capture::reset_attached();
        }
        _ => {}
    });
}

/// 窗口内宽高（物理像素）与工具栏高（物理像素）。
/// 窗口刚 build 出来那一瞬 inner_size() 可能还是 0 或极小，这里兜一个合理值，
/// 真正的尺寸由窗口 Resized 事件 + relayout_soon() 纠正回来。
fn window_geom(win: &Window<Wry>) -> (u32, u32, u32) {
    let scale = win.scale_factor().unwrap_or(1.25);
    let phys = win.inner_size().unwrap_or(PhysicalSize::new(1600, 1100));
    let w = if phys.width < 480 { 1600 } else { phys.width };
    let h = if phys.height < 400 { 1100 } else { phys.height };
    let bar_px = ((BAR_H * scale).round() as u32).max(44);
    (w, h, bar_px.min(h.saturating_sub(160)))
}

/// 窗口完成布局前拿到的尺寸不可信，几个时间点各纠正一次
fn relayout_soon(win: &Window<Wry>) {
    for delay in [120u64, 500, 1200] {
        let w = win.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(delay));
            let inner = w.clone();
            let _ = w.run_on_main_thread(move || layout(&inner));
        });
    }
}

/// 窗口尺寸变了：工具栏贴顶，活动标签铺满剩下的区域
fn layout(win: &Window<Wry>) {
    let (win_w, win_h, bar_px) = window_geom(win);
    let content_h = win_h.saturating_sub(bar_px).max(1);

    // 工具栏自己也得跟着窗口走，否则拉大窗口后它停在原来的宽度
    if let Some(ui) = win.get_webview(UI_LABEL) {
        let _ = ui.set_bounds(tauri::Rect {
            position: PhysicalPosition::new(0, 0).into(),
            size: PhysicalSize::new(win_w, bar_px).into(),
        });
    }

    let g = ctx().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cx) = g.as_ref() else { return };
    for (i, tab) in cx.tabs.iter().enumerate() {
        let active = i == cx.active;
        let _ = tab.webview.set_bounds(tauri::Rect {
            position: PhysicalPosition::new(0, bar_px as i32).into(),
            size: PhysicalSize::new(win_w, content_h).into(),
        });
        let _ = if active {
            tab.webview.show()
        } else {
            tab.webview.hide()
        };
    }
}

/// 加一个默认身份的标签（工具栏、站内新窗口、播放页走这里）
fn add_tab(app: &AppHandle, target: tauri::Url, activate: bool) {
    let target_text = target.to_string();
    if let Err(e) = add_tab_with(app, target, activate, None, None, None) {
        eprintln!("[q-browser] 新建标签失败（{target_text}）: {e}");
    }
}

/// 新建标签并返回它的 label。
///
/// 所有「要等主线程」的活儿都不能在这个调用里同步做：`with_webview` 的回调
/// 靠主线程消息泵，而站内新窗口（`on_new_window`）的回调本身就跑在主线程上，
/// 在那里阻塞等待就会死锁。所以这里只把建标签排进主线程，注入 cookie、
/// 装跳页闸门、导航交给独立线程按 label 补。
fn add_tab_with(
    app: &AppHandle,
    target: tauri::Url,
    activate: bool,
    profile: Option<std::path::PathBuf>,
    cookies: Option<String>,
    all_frames: Option<String>,
) -> Result<String> {
    let label = reserve_label()?;
    // 所有标签都先停在空白页：独立线程要先把桌面 Edge 身份装好（UA-CH、
    // chrome.webview 隐藏脚本），再注入 cookie，最后才导航到目标页。
    let goto = "about:blank"
        .parse::<tauri::Url>()
        .map_err(|e| AppError::Platform(format!("空白页地址无效：{e}")))?;
    let nav_text = target.to_string();
    let a = app.clone();
    let lbl = label.clone();
    app.run_on_main_thread(move || {
        if let Err(e) = add_tab_inner(&a, &lbl, goto, activate, profile, all_frames) {
            crate::diag::log("web", &format!("[q-browser] 新建标签失败：{e}"));
        }
    })
    .map_err(|e| AppError::Platform(format!("调度新建标签失败：{e}")))?;

    // 标签 webview 是异步挂上的：等它出现再注入登录态 / 装闸门 / 导航
    let worker_app = app.clone();
    let worker_label = label.clone();
    std::thread::spawn(move || {
        let Some(wv) = wait_tab(&worker_app, &worker_label) else {
            crate::diag::log(
                "web",
                &format!("[{worker_label}] 标签没有挂上 webview，本次打开中止"),
            );
            return;
        };
        // 答题中拦住手动跳页：与旧的独立浏览器窗口行为一致，装不上只记日志
        #[cfg(target_os = "windows")]
        if let Err(e) = crate::platform::install_browser_tab_guard(&wv) {
            crate::diag::log("web", &format!("[{worker_label}] 安装跳页闸门失败：{e}"));
        }
        // 在首次导航之前把浏览器标识对齐桌面 Edge，并隐藏 WebView2 宿主对象。
        // 身份安装失败只降级记日志，不能把正常浏览/登录一起拦掉。
        #[cfg(target_os = "windows")]
        if let Err(e) = crate::webview_identity::apply_edge_desktop(&wv) {
            crate::diag::log(
                "web",
                &format!("[{worker_label}] 安装桌面 Edge 身份失败，继续以原生环境导航：{e}"),
            );
        }
        if let Some(text) = cookies {
            #[cfg(target_os = "windows")]
            {
                // 注入失败就不导航：带着未登录态进考试页只会跳登录，等于白开
                if let Err(e) = crate::platform::inject_cookies_webview(&wv, &nav_text, &text) {
                    crate::diag::log(
                        "web",
                        &format!("[{worker_label}] 注入登录态失败，不导航：{e}"),
                    );
                    return;
                }
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = &text;
            }
        }
        if let Err(e) = wv.navigate(target) {
            crate::diag::log("web", &format!("[{worker_label}] 打开网页失败：{e}"));
        }
    });
    Ok(label)
}

/// 等标签 webview 挂上（最多约 5 秒）
fn wait_tab(app: &AppHandle, label: &str) -> Option<Webview<Wry>> {
    for _ in 0..100 {
        if let Some(wv) = app.get_webview(label) {
            return Some(wv);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    None
}

/// 占一个标签序号（`q-tab-N`）。
///
/// 标签真正创建前就确定 label，调用方（考试直达）才能立刻拿它去轮询页面。
fn reserve_label() -> Result<String> {
    let mut g = ctx().lock().unwrap_or_else(|e| e.into_inner());
    let cx = g
        .as_mut()
        .ok_or_else(|| AppError::Platform("浏览器状态丢了".into()))?;
    cx.seq += 1;
    Ok(format!("q-tab-{}", cx.seq))
}

fn add_tab_inner(
    app: &AppHandle,
    label: &str,
    initial: tauri::Url,
    activate: bool,
    profile: Option<std::path::PathBuf>,
    all_frames: Option<String>,
) -> Result<()> {
    let win = app
        .get_window(SHELL_LABEL)
        .ok_or_else(|| AppError::Platform("浏览器窗口不在了".into()))?;

    // 这个标签是不是用了专用身份（认证页的节点身份 / 考试直达的临时身份）。
    // 专用身份标签里的 window.open 必须留在本标签内：新开标签会换成窗口默认
    // 身份，注入的登录态就丢了，考试页会直接跳登录。
    let isolated = profile.is_some();

    let (tx_port, bili_port, profile) = {
        let mut g = ctx().lock().unwrap_or_else(|e| e.into_inner());
        let cx = g
            .as_mut()
            .ok_or_else(|| AppError::Platform("浏览器状态丢了".into()))?;
        // 先把旧的都藏起来，新增的标签在最上层
        for t in cx.tabs.iter() {
            let _ = t.webview.hide();
        }
        (
            cx.tx_port,
            cx.bili_port,
            profile.unwrap_or_else(|| cx.profile.clone()),
        )
    };

    let (win_w, win_h, bar_px) = window_geom(&win);

    let url_text = initial.to_string();
    // 每个标签都用这份身份：cookie / localStorage / 缓存不与其他账号混
    let mut builder = WebviewBuilder::new(label.to_string(), WebviewUrl::External(initial))
        .data_directory(profile.clone());
    // 调试端口按环境显式声明：默认身份 9223；专用身份用 0（动态，
    // 实际端口写在该身份目录 DevToolsActivePort）。
    builder = builder.additional_browser_args(&crate::platform::browser_args_with_debug_port(
        if isolated {
            0
        } else {
            crate::platform::REMOTE_DEBUG_PORT
        },
    ));

    // 腾讯视频播放页：把直通播放层注入进去（主世界脚本，绕开页面 CSP）
    if crate::txvip::should_handle(&url_text) {
        let (hls_js, ui_js) = crate::txvip::init_scripts(tx_port);
        builder = builder.initialization_script(hls_js).initialization_script(ui_js);
    }
    // 哔哩哔哩番剧页：挂一颗悬浮按钮，点了在新标签里的本地播放器播
    if crate::bilivip::should_handle(&url_text) {
        builder = builder.initialization_script(crate::bilivip::init_script(bili_port));
    }
    // 通用答题助手：与内置浏览窗口同一套启动脚本（小白点 + Alt+G）。
    // 标签页是 child webview，轮询靠 watch_browser_tab 单独登记。
    #[cfg(target_os = "windows")]
    {
        // 认证/考试页保留防失焦守卫（页面会查失焦）；普通标签跳过这层，
        // 否则播放器和页面事件注册都会被这层代理拖慢。
        let boot = if isolated {
            crate::platform::cert_boot_script()
        } else {
            crate::platform::page_boot_script()
        };
        builder = builder.initialization_script(boot);
        // 模拟定位：多标签里的签到页也要吃同一份坐标。anchor 为 null 时这层
        // 等价于原生（getter 直接返回真 Geolocation），所以开到不开都安全。
        builder =
            builder.initialization_script(crate::platform::mock_geo_script(app));
    }
    // 专用身份标签（认证页 / 考试直达）保留桌面键鼠形态补充（vendor / 触控点 /
    // matchMedia）；UA 与 UA-CH 不再在这里写死旧版 Chrome，统一由
    // `webview_identity::apply_edge_desktop` 在首次导航前对齐真实桌面 Edge。
    if isolated {
        #[cfg(target_os = "windows")]
        {
            builder = builder.initialization_script(crate::platform::desktop_ua_script());
        }
    }
    // 认证页的刷脸弹窗跑在子 frame 里：这种脚本必须覆盖所有 frame
    if let Some(js) = all_frames {
        builder = builder.initialization_script_for_all_frames(js);
    }

    // 腾讯站的链接大量是 target=_blank / window.open。WebView2 默认把新窗口
    // 直接拒掉，表现就是「页面里的链接点了没反应、网站进不去」。这里改成新开标签。
    let pop_app = app.clone();
    let pop_label = label.to_string();
    builder = builder.on_new_window(move |url, _features| {
        if isolated {
            if let Some(wv) = pop_app.get_webview(&pop_label) {
                let _ = wv.navigate(url);
            }
        } else {
            add_tab(&pop_app, url, true);
        }
        tauri::webview::NewWindowResponse::Deny
    });

    // 标题与地址回写状态，工具栏每 600ms 轮询时自然就更新了
    let lbl = label.to_string();
    builder = builder.on_document_title_changed(move |_wv, title| {
        let mut g = ctx().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cx) = g.as_mut() {
            if let Some(t) = cx.tabs.iter_mut().find(|t| t.label == lbl) {
                t.title = title;
            }
        }
    });
    let lbl2 = label.to_string();
    builder = builder.on_page_load(move |wv, payload| {
        if !matches!(payload.event(), tauri::webview::PageLoadEvent::Finished) {
            return;
        }
        let u = payload.url().to_string();
        if u.contains("rencaiya.vip") {
            let wv2 = wv.clone();
            std::thread::spawn(move || {
                let Ok(list) = wv2.cookies() else {
                    return;
                };
                let pairs = list
                    .iter()
                    .map(|c| (c.name().to_string(), c.value().to_string()))
                    .collect::<Vec<_>>();
                if let Err(e) = crate::cmd_accounts::sync_browser_rencaiya_login(pairs) {
                    crate::diag::log("rencaiya", &format!("内置浏览器登录回写节点失败：{e}"));
                }
            });
        }
        let mut g = ctx().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cx) = g.as_mut() {
            if let Some(t) = cx.tabs.iter_mut().find(|t| t.label == lbl2) {
                t.url = u;
            }
        }
    });

    let wv = win
        .add_child(
            builder,
            PhysicalPosition::new(0, bar_px as i32),
            PhysicalSize::new(win_w, win_h.saturating_sub(bar_px).max(1)),
        )
        .map_err(|e| AppError::Platform(format!("标签创建失败：{e}")))?;

    // 标签 webview 就绪后登记进通用答题轮询（顶层窗口那套轮询不认识 q-tab-*）
    #[cfg(target_os = "windows")]
    crate::platform::watch_browser_tab(app, label);

    {
        let mut g = ctx().lock().unwrap_or_else(|e| e.into_inner());
        let cx = g
            .as_mut()
            .ok_or_else(|| AppError::Platform("浏览器状态丢了".into()))?;
        cx.tabs.push(Tab {
            label: label.to_string(),
            webview: wv.clone(),
            url: url_text,
            title: String::new(),
        });
        if activate {
            cx.active = cx.tabs.len() - 1;
        }
    }
    layout(&win);
    let _ = wv.show();
    let _ = wv.set_focus();
    crate::capture::attach(&wv, wv.label());
    Ok(())
}

fn switch_tab(i: usize) {
    let win_label = {
        let mut g = ctx().lock().unwrap_or_else(|e| e.into_inner());
        let Some(cx) = g.as_mut() else { return };
        if i >= cx.tabs.len() {
            return;
        }
        cx.active = i;
        cx.window.label().to_string()
    };
    let _ = win_label;
    let g = ctx().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cx) = g.as_ref() {
        for (idx, t) in cx.tabs.iter().enumerate() {
            if idx == i {
                let _ = t.webview.show();
                let _ = t.webview.set_focus();
            } else {
                let _ = t.webview.hide();
            }
        }
    }
}

fn close_tab(i: Option<usize>) {
    let (label, remaining) = {
        let mut g = ctx().lock().unwrap_or_else(|e| e.into_inner());
        let Some(cx) = g.as_mut() else { return };
        let idx = i.unwrap_or(cx.active);
        if idx >= cx.tabs.len() {
            return;
        }
        let tab = cx.tabs.remove(idx);
        let _ = tab.webview.close();
        if cx.active >= cx.tabs.len() && !cx.tabs.is_empty() {
            cx.active = cx.tabs.len() - 1;
        }
        (cx.window.label().to_string(), cx.tabs.len())
    };
    let _ = label;
    if remaining == 0 {
        // 最后一个标签关掉就收窗口，和普通浏览器一致
        let g = ctx().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cx) = g.as_ref() {
            let _ = cx.window.close();
        }
        return;
    }
    let g = ctx().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cx) = g.as_ref() {
        let a = cx.active;
        for (idx, t) in cx.tabs.iter().enumerate() {
            let _ = if idx == a {
                t.webview.show()
            } else {
                t.webview.hide()
            };
        }
    }
}

fn active_webview() -> Option<Webview<Wry>> {
    let g = ctx().lock().unwrap_or_else(|e| e.into_inner());
    let cx = g.as_ref()?;
    cx.tabs.get(cx.active).map(|t| t.webview.clone())
}

/// 当前活动标签的 webview label（`q-tab-N`）。
///
/// 浏览器控制层（webctl）靠它找到「智能体该操作哪个标签」；窗口没开或
/// 没有标签时返回 None，由调用方决定是报错还是拉起浏览器。
pub fn active_tab_label() -> Option<String> {
    let g = ctx().lock().unwrap_or_else(|e| e.into_inner());
    let cx = g.as_ref()?;
    cx.tabs.get(cx.active).map(|t| t.label.clone())
}

/// 找 URL 含 `url_part` 片段的标签（不限是否活动标签）。
/// 科研源引导用：PubScholar 凭证要从「真实页面的上下文」取，
/// 有现成标签直接用，没有由调用方经 [`open`] 拉起。
pub fn tab_label_for(url_part: &str) -> Option<String> {
    let g = ctx().lock().unwrap_or_else(|e| e.into_inner());
    let cx = g.as_ref()?;
    cx.tabs
        .iter()
        .find(|t| t.url.contains(url_part))
        .map(|t| t.label.clone())
}

/// url 是否落在登录页（守护模式「窗口现形」与外部 AI 登录等待协议的信号）
///
/// 按域名/路径关键词识别。判定只用于把窗口摆到用户面前，误判（业务页带了
/// login 字样的跳转参数）最多是多显示一次窗口，代价可接受；漏判才致命。
fn looks_like_login(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    ["sso.", "passport", "login", "signin", "sign-in"]
        .iter()
        .any(|mark| lower.contains(mark))
}

/// 守护模式（`qingqian.exe --browser-daemon`）：无界面进程，浏览器窗口
/// 全部隐藏，只为外部 AI 的冷启动接管服务。建窗/复用窗口时按它决定可见性。
pub fn daemon_mode() -> bool {
    static DAEMON: OnceLock<bool> = OnceLock::new();
    *DAEMON.get_or_init(|| std::env::args().any(|a| a == "--browser-daemon"))
}

// ---------------- CDP 环境 / 登录看门狗 ----------------

const BOOT_LABEL: &str = "q-cdp-boot";

/// 启动即建好标签环境（9223），外部 AI 落地就能 `Target.createTarget`。
pub(crate) fn ensure_cdp_env(app: &AppHandle) -> Result<()> {
    if app.get_webview_window(BOOT_LABEL).is_some() {
        return Ok(());
    }
    let profile = profile_dir()?;
    std::fs::create_dir_all(&profile)
        .map_err(|e| AppError::Platform(format!("创建浏览器身份目录失败：{e}")))?;
    let url: tauri::Url = "about:blank"
        .parse()
        .map_err(|e| AppError::Platform(format!("引导页地址：{e}")))?;
    tauri::WebviewWindowBuilder::new(app, BOOT_LABEL, WebviewUrl::External(url))
        .visible(false)
        .inner_size(80.0, 60.0)
        .data_directory(profile)
        .additional_browser_args(&crate::platform::browser_args_with_debug_port(
            crate::platform::REMOTE_DEBUG_PORT,
        ))
        .build()
        .map_err(|e| AppError::Platform(format!("CDP 环境引导失败：{e}")))?;
    Ok(())
}

fn start_login_watch(app: &AppHandle) {
    static WATCH: OnceLock<()> = OnceLock::new();
    WATCH.get_or_init(|| {
        let app = app.clone();
        let _ = std::thread::Builder::new()
            .name("q-login-watch".into())
            .spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(2));
                login_watch_tick(&app);
            });
    });
}

fn login_watch_tick(app: &AppHandle) {
    let Some(urls) = cdp_targets() else { return };
    let Some(url) = urls.into_iter().find(|u| looks_like_login(u)) else {
        return;
    };
    let app2 = app.clone();
    let _ = app.run_on_main_thread(move || reveal_login(app2, url));
}

fn cdp_targets() -> Option<Vec<String>> {
    let mut s = TcpStream::connect(("127.0.0.1", crate::platform::REMOTE_DEBUG_PORT)).ok()?;
    let _ = s.set_read_timeout(Some(std::time::Duration::from_millis(800)));
    s.write_all(b"GET /json/list HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .ok()?;
    let mut text = String::new();
    s.read_to_string(&mut text).ok()?;
    let body = text.split("\r\n\r\n").nth(1)?;
    let v: serde_json::Value = serde_json::from_str(body.trim()).ok()?;
    Some(
        v.as_array()?
            .iter()
            .filter(|t| t["type"] == "page")
            .filter_map(|t| t["url"].as_str().map(String::from))
            .collect(),
    )
}

fn reveal_login(app: AppHandle, url: String) {
    let already = ctx()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|cx| cx.tabs.iter().any(|t| t.url == url))
        .unwrap_or(false);
    if !already {
        let _ = open(&app, &url);
    }
    if let Some(win) = app.get_window(SHELL_LABEL) {
        let _ = win.show();
        let _ = win.set_focus();
    }
}

/// 取当前活动标签在某个域（子域也算）下的 Cookie，拼成 `a=1; b=2` 供回环代理复用登录态。
/// 拿不到就返回空串，调用方按匿名处理。
pub fn active_cookie_header(host_part: &str) -> String {
    let Some(wv) = active_webview() else {
        return String::new();
    };
    let Ok(list) = wv.cookies() else {
        return String::new();
    };
    list.iter()
        .filter(|c| {
            // host-only cookie（domain 为空）也必须带上：B 站的 SESSDATA
            // 经常是 host-only，漏掉它就等于没登录。
            c.domain()
                .map(|d| d.trim_start_matches('.').contains(host_part))
                .unwrap_or(true)
        })
        .map(|c| format!("{}={}", c.name(), c.value()))
        .collect::<Vec<_>>()
        .join("; ")
}

fn state_json() -> String {
    let cap = crate::capture::status();
    let g = ctx().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cx) = g.as_ref() else {
        return format!(
            r#"{{"tabs":[],"active":-1,"cap":{},"capCount":0}}"#,
            cap.on
        );
    };
    let items: Vec<String> = cx
        .tabs
        .iter()
        .enumerate()
        .map(|(i, t)| {
            format!(
                r#"{{"i":{i},"title":{},"url":{},"active":{}}}"#,
                json_str(&t.title),
                json_str(&t.url),
                i == cx.active
            )
        })
        .collect();
    format!(
        r#"{{"tabs":[{}],"active":{},"cap":{},"capCount":{}}}"#,
        items.join(","),
        cx.active,
        cap.on,
        cap.count
    )
}

fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ---------------- 工具栏本地服务 ----------------

/// 工具栏端口：人脸核验页要用它当代取通道（页面自己 fetch 会被图床的 CORS 拦）
pub fn ui_port() -> Option<u16> {
    PORT.get().copied()
}

/// 同上，但保证端口已经起来：刷脸窗口可能比浏览器窗口更早打开
pub fn ensure_ui_port(app: &AppHandle) -> Option<u16> {
    ui_port().or_else(|| ensure_ui_server(app.clone()).ok())
}

/// 工具栏本地服务。幂等：端口起过一次就复用（PORT OnceLock）。
/// 科研工作台的抓包查看页（▤）也由它供页，所以 pub(crate)。
///
/// 端口策略：优先固定 [`AI_PORT`]（外部 AI 自治接管的固定发现地址），
/// 被占用时回退随机端口，并把实际端口写进数据目录 `browser_port.txt`——
/// 外部工具读这个文件永远能找到当前端口。
pub(crate) fn ensure_ui_server(app: AppHandle) -> Result<u16> {
    if let Some(p) = PORT.get() {
        return Ok(*p);
    }
    let listener = TcpListener::bind(("127.0.0.1", AI_PORT))
        .or_else(|_| TcpListener::bind("127.0.0.1:0"))
        .map_err(|e| AppError::Platform(format!("工具栏端口绑定失败：{e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| AppError::Platform(format!("工具栏端口：{e}")))?
        .port();
    PORT.set(port).ok();
    record_ui_port(&app, port);
    let ui_app = app.clone();
    std::thread::Builder::new()
        .name("q-browser-ui".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let a = ui_app.clone();
                std::thread::spawn(move || {
                    let _ = serve(&mut s, &a);
                });
            }
        })
        .map_err(|e| AppError::Platform(format!("工具栏线程：{e}")))?;
    let boot = app.clone();
    let _ = app.run_on_main_thread(move || {
        let _ = ensure_cdp_env(&boot);
    });
    start_login_watch(&app);
    Ok(port)
}

/// 外部 AI 自治接管的固定端口（CDP 是 9223，标签管理是这里）
pub(crate) const AI_PORT: u16 = 9224;

/// 把实际端口落到数据目录，外部工具的发现兜底（固定端口被占时用）
fn record_ui_port(_app: &AppHandle, port: u16) {
    // 端口是设备级的发现信息，归共享区（与 lib.rs 的读取方同一路径）
    if let Ok(dir) = crate::paths::shared() {
        let _ = std::fs::write(dir.join("browser_port.txt"), port.to_string());
    }
}

fn serve(stream: &mut TcpStream, app: &AppHandle) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(1500)));
    let mut buf = [0u8; 8192];
    let n = stream.read(&mut buf)?;
    if n == 0 {
        return Ok(());
    }
    let head = String::from_utf8_lossy(&buf[..n]);
    let mut parts = head.lines().next().unwrap_or("").split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    if method == "OPTIONS" {
        return reply(stream, 204, "text/plain", "");
    }

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };

    match path {
        "/bar" => return reply(stream, 200, "text/html; charset=utf-8", UI_HTML),
        "/player" => return reply(stream, 200, "text/html; charset=utf-8", PLAYER_HTML),
        "/hls.js" => {
            return reply(
                stream,
                200,
                "application/javascript; charset=utf-8",
                HLS_JS,
            );
        }
        "/api/state" => {
            return reply(stream, 200, "application/json", &state_json());
        }
        "/api/new" => {
            let u = param(query, "u").unwrap_or_else(|| String::new());
            // 外部 AI 全自动接管入口：浏览器窗口不在就整个拉起（含工具栏与状态），
            // 在就只加标签。两种情况都不需要人工点任何东西。
            if app.get_window(SHELL_LABEL).is_some() {
                add_tab(app, parse_http(&u).unwrap_or_else(|_| parse_http("").unwrap()), true);
            } else if let Err(e) = open(app, &u) {
                let body = format!(r#"{{"ok":false,"err":{}}}"#, json_str(&e.to_string()));
                return reply(stream, 200, "application/json", &body);
            }
            return reply(stream, 200, "application/json", r#"{"ok":true}"#);
        }
        // 守护模式的停止开关：普通模式的控制服务随应用生命周期，不允许被远程停掉
        "/api/shutdown" => {
            if daemon_mode() {
                let _ = app.exit(0);
                return reply(stream, 200, "application/json", r#"{"ok":true}"#);
            }
            return reply(
                stream,
                200,
                "application/json",
                r#"{"ok":false,"err":"仅守护模式（--browser-daemon）支持远程停止"}"#,
            );
        }
        "/api/close" => {
            close_tab(param(query, "i").and_then(|s| s.parse().ok()));
            return reply(stream, 200, "application/json", r#"{"ok":true}"#);
        }
        "/api/switch" => {
            if let Some(i) = param(query, "i").and_then(|s| s.parse::<usize>().ok()) {
                switch_tab(i);
            }
            return reply(stream, 200, "application/json", r#"{"ok":true}"#);
        }
        "/api/go" => {
            let ok = if let Some(u) = param(query, "u") {
                // 本地导航关键字优先：输入 qq学习通 / qq博思 直接回主窗口账号卡片页
                if let Some(platform) = app_alias(&u) {
                    jump_to_accounts(app, platform);
                    return reply(stream, 200, "application/json", r#"{"ok":true}"#);
                }
                // 地址栏里输的是 `v.qq.com` 这种裸域名，也得能走
                let target = normalize(&u);
                match parse_http(&target) {
                    Ok(url) => {
                        let done = if let Some(wv) = active_webview() {
                            wv.navigate(url).is_ok()
                        } else {
                            false
                        };
                        done
                    }
                    Err(_) => false,
                }
            } else {
                false
            };
            let body = if ok {
                r#"{"ok":true}"#
            } else {
                r#"{"ok":false,"err":"地址解析失败"}"#
            };
            return reply(stream, 200, "application/json", body);
        }
        "/capture" => return reply(stream, 200, "text/html; charset=utf-8", CAPTURE_HTML),
        "/api/capture" => {
            // 带 on=1/0 是设置，不带是查询；订阅本来就常挂，开关只管写盘
            let on = match param(query, "on").as_deref() {
                Some("1") => Some(true),
                Some("0") => Some(false),
                _ => None,
            };
            let mut err = String::new();
            if let Some(want) = on {
                if want && !crate::capture::is_on() {
                    if let Err(e) = crate::capture::enable(app) {
                        err = e.to_string();
                    }
                } else if !want && crate::capture::is_on() {
                    crate::capture::disable();
                }
            }
            let st = crate::capture::status();
            let body = format!(
                r#"{{"on":{},"file":{},"count":{},"since":{},"err":{}}}"#,
                st.on,
                json_str(&st.file),
                st.count,
                json_str(&st.since),
                json_str(&err)
            );
            return reply(stream, 200, "application/json", &body);
        }
        "/api/capture/tail" => {
            let n = param(query, "n")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(400)
                .clamp(20, 5000);
            return reply(stream, 200, "text/plain; charset=utf-8", &crate::capture::tail(n));
        }
        "/api/capture/open" => {
            let err = crate::capture::open_dir(app)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
            let body = format!(r#"{{"ok":{},"err":{}}}"#, err.is_empty(), json_str(&err));
            return reply(stream, 200, "application/json", &body);
        }
        "/api/back" => {
            if let Some(wv) = active_webview() {
                let _ = wv.eval("history.back()");
            }
            return reply(stream, 200, "application/json", r#"{"ok":true}"#);
        }
        "/api/fwd" => {
            if let Some(wv) = active_webview() {
                let _ = wv.eval("history.forward()");
            }
            return reply(stream, 200, "application/json", r#"{"ok":true}"#);
        }
        "/api/reload" => {
            if let Some(wv) = active_webview() {
                let _ = wv.reload();
            }
            return reply(stream, 200, "application/json", r#"{"ok":true}"#);
        }
        // 人脸核验页的参考图代取：图床（minio）不给 `Access-Control-Allow-Origin`，
        // 页面脚本 fetch 必然被拦，只有 <img> 能显示。这里由桌面侧取回来，
        // 再从这个已带 CORS 头的端口把字节吐给页面。
        "/facecam/ref" => {
            let u = param(query, "u").unwrap_or_default();
            let account = param(query, "a").unwrap_or_default();
            match crate::facecam::proxy_image(app, &u, &account) {
                Ok((ctype, bytes)) => return reply_bytes(stream, 200, &ctype, &bytes),
                Err(e) => {
                    crate::diag::log(
                        "facecam",
                        &format!("参考图代取失败 [{account}] {u}：{e}"),
                    );
                    return reply(stream, 502, "text/plain; charset=utf-8", &e);
                }
            }
        }
        // 页面侧观测通道：喂的是哪张脸、faceVerify 的 is_match 是什么，全靠它进日志
        "/facecam/report" => {
            let k = param(query, "k").unwrap_or_default();
            let m = param(query, "m").unwrap_or_default();
            crate::diag::log("facecam", &format!("页面回报 {k}：{m}"));
            return reply(stream, 200, "application/json", r#"{"ok":true}"#);
        }
        _ => {}
    }
    reply(stream, 404, "text/plain; charset=utf-8", "not found")
}

fn param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else { continue };
        if k == key {
            return Some(
                urlencoding::decode(v)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| v.to_string()),
            );
        }
    }
    None
}

fn reply(stream: &mut TcpStream, code: u16, ctype: &str, body: &str) -> std::io::Result<()> {
    reply_bytes(stream, code, ctype, body.as_bytes())
}

/// 二进制版本：参考图是 JPEG/PNG，按 `&str` 走会把字节改坏
fn reply_bytes(stream: &mut TcpStream, code: u16, ctype: &str, body: &[u8]) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {code} {}\r\n\
         Content-Type: {ctype}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Connection: close\r\n\r\n",
        if code == 200 { "OK" } else { "ERR" },
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}
