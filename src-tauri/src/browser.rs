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
    Webview, WebviewUrl, Window, WindowBuilder, WindowEvent, Wry,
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
}

static CTX: OnceLock<Mutex<Option<Ctx>>> = OnceLock::new();
static PORT: OnceLock<u16> = OnceLock::new();

fn ctx() -> &'static Mutex<Option<Ctx>> {
    CTX.get_or_init(|| Mutex::new(None))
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

/// 打开一个标签页；窗口已在就复用它
pub fn open(app: &AppHandle, raw: &str) -> Result<()> {
    let target = parse_http(raw)?;
    if let Some(win) = app.get_window(SHELL_LABEL) {
        let _ = win.show();
        let _ = win.set_focus();
        add_tab(app, target, true);
        return Ok(());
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

    let win = WindowBuilder::new(app, SHELL_LABEL)
        .title(SHELL_TITLE)
        .inner_size(1000.0, 620.0)
        .min_inner_size(560.0, 400.0)
        .build()
        .map_err(|e| AppError::Platform(format!("浏览器窗口起不来：{e}")))?;
    // build 之后才能用物理像素定尺寸，避免 DPI 虚化把窗口顶出屏幕
    let _ = win.set_size(PhysicalSize::new(phys_w, phys_h));
    let _ = win.center();

    let port = ensure_ui_server(app.clone())?;
    // 抓包要排除工具栏自己的端口，否则查看页轮询会把自己写进日志
    crate::capture::set_self_port(port);
    // 直通播放要的是 txvip 那个服务，不是工具栏这个
    let tx_port = crate::txvip::ensure_server(app.clone())?;
    // B 站番剧走自己的一套回环代理，和腾讯互不影响
    let bili_port = crate::bilivip::ensure_server(app.clone())?;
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
        });
    }

    install_window_hooks(&win);
    add_tab(app, target, true);
    relayout_soon(&win);
    Ok(())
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

/// 加一个标签并激活；必须在主线程调用
fn add_tab(app: &AppHandle, target: tauri::Url, activate: bool) {
    let a = app.clone();
    let url_text = target.to_string();
    let _ = app.run_on_main_thread(move || {
        if let Err(e) = add_tab_inner(&a, target, activate) {
            eprintln!("[q-browser] 新建标签失败: {e}");
        }
    });
    let _ = url_text;
}

fn add_tab_inner(app: &AppHandle, target: tauri::Url, activate: bool) -> Result<()> {
    let win = app
        .get_window(SHELL_LABEL)
        .ok_or_else(|| AppError::Platform("浏览器窗口不在了".into()))?;

    let (label, tx_port, bili_port, seq) = {
        let mut g = ctx().lock().unwrap_or_else(|e| e.into_inner());
        let cx = g
            .as_mut()
            .ok_or_else(|| AppError::Platform("浏览器状态丢了".into()))?;
        cx.seq += 1;
        let label = format!("q-tab-{}", cx.seq);
        let seq = cx.seq;
        // 先把旧的都藏起来，新增的标签在最上层
        for t in cx.tabs.iter() {
            let _ = t.webview.hide();
        }
        (label, cx.tx_port, cx.bili_port, seq)
    };
    let _ = seq;

    let (win_w, win_h, bar_px) = window_geom(&win);

    let url_text = target.to_string();
    let mut builder = WebviewBuilder::new(label.clone(), WebviewUrl::External(target));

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
        builder = builder.initialization_script(crate::platform::page_boot_script());
        // 模拟定位：多标签里的签到页也要吃同一份坐标。anchor 为 null 时这层
        // 等价于原生（getter 直接返回真 Geolocation），所以开到不开都安全。
        builder =
            builder.initialization_script(crate::platform::mock_geo_script(app));
    }

    // 腾讯站的链接大量是 target=_blank / window.open。WebView2 默认把新窗口
    // 直接拒掉，表现就是「页面里的链接点了没反应、网站进不去」。这里改成新开标签。
    let pop_app = app.clone();
    builder = builder.on_new_window(move |url, _features| {
        add_tab(&pop_app, url, true);
        tauri::webview::NewWindowResponse::Deny
    });

    // 标题与地址回写状态，工具栏每 600ms 轮询时自然就更新了
    let lbl = label.clone();
    builder = builder.on_document_title_changed(move |_wv, title| {
        let mut g = ctx().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cx) = g.as_mut() {
            if let Some(t) = cx.tabs.iter_mut().find(|t| t.label == lbl) {
                t.title = title;
            }
        }
    });
    let lbl2 = label.clone();
    builder = builder.on_page_load(move |_wv, payload| {
        if !matches!(payload.event(), tauri::webview::PageLoadEvent::Finished) {
            return;
        }
        let u = payload.url().to_string();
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
    crate::platform::watch_browser_tab(app, &label);

    {
        let mut g = ctx().lock().unwrap_or_else(|e| e.into_inner());
        let cx = g
            .as_mut()
            .ok_or_else(|| AppError::Platform("浏览器状态丢了".into()))?;
        cx.tabs.push(Tab {
            label,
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
    // 抓包开着就给新标签挂上订阅（attach 自己会切到别的线程，不占主线程）
    if crate::capture::is_on() {
        crate::capture::attach(&wv, wv.label());
    }
    Ok(())
}

/// 给已经在跑的所有标签补挂 CDP 订阅（刚打开抓包开关时用）
fn attach_all_tabs() {
    let wvs: Vec<Webview<Wry>> = {
        let g = ctx().lock().unwrap_or_else(|e| e.into_inner());
        match g.as_ref() {
            Some(cx) => cx.tabs.iter().map(|t| t.webview.clone()).collect(),
            None => Vec::new(),
        }
    };
    for wv in wvs {
        crate::capture::attach(&wv, wv.label());
    }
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

fn ensure_ui_server(app: AppHandle) -> Result<u16> {
    if let Some(p) = PORT.get() {
        return Ok(*p);
    }
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| AppError::Platform(format!("工具栏端口绑定失败：{e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| AppError::Platform(format!("工具栏端口：{e}")))?
        .port();
    PORT.set(port).ok();
    std::thread::Builder::new()
        .name("q-browser-ui".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let a = app.clone();
                std::thread::spawn(move || {
                    let _ = serve(&mut s, &a);
                });
            }
        })
        .map_err(|e| AppError::Platform(format!("工具栏线程：{e}")))?;
    Ok(port)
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
            add_tab(app, parse_http(&u).unwrap_or_else(|_| parse_http("").unwrap()), true);
            return reply(stream, 200, "application/json", r#"{"ok":true}"#);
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
            // 带 on=1/0 是设置，不带是查询；开启时顺手给已有标签补订阅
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
                    } else {
                        attach_all_tabs();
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
