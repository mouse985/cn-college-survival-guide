//! 远程面试助手：隐藏主窗口 + 全穿透悬浮窗 + Esc 连击唤回。
//!
//! 只做三件事，不碰任何既有业务：
//! 1. 建一个透明、无边框、置顶、不占任务栏、不抢焦点、鼠标全穿透的悬浮窗；
//! 2. 把主窗口从桌面与任务栏上收起来；
//! 3. 用 `WH_KEYBOARD_LL` 只观察不拦截 Esc，连按 5 次把主窗口叫回来。
//!
//! 为什么不把 Esc 注册成全局快捷键：`RegisterHotKey` 会独占这个键，
//! 用户在任何软件里按 Esc 都会被吞掉；底层键盘钩子只读计数，原样放行。
//!
//! 托盘图标：本项目目前没有托盘图标，所以「隐藏托盘」这一步没有对象可处理；
//! 将来若引入 `TrayIconBuilder`，在 `start` / `stop` 里同步 `set_visible`。

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};
use tauri::AppHandle;
#[cfg(windows)]
use tauri::{Emitter, Manager};

use crate::error::{AppError, Result};

/// 助手是否处于「已开启」状态：主窗口已收起、悬浮窗在桌面。
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// 主窗口当前是否可见（Esc 唤回 / 重新隐藏后回报给控制台）。
static CONSOLE_VISIBLE: AtomicBool = AtomicBool::new(true);
/// 防录屏开关：每次进程启动都是开着的，不落盘（用户明确要求）。
static CAPTURE_GUARD: AtomicBool = AtomicBool::new(true);
/// 防录屏实际生效的模式：0 关闭、1 exclude（录制里完全不出现）、2 black（录制里是黑块）
static CAPTURE_MODE: AtomicU8 = AtomicU8::new(0);
/// 悬浮窗当前内容：页面挂载时补拉一次，之后靠事件增量更新。
static CONTENT: LazyLock<Mutex<OverlayContent>> =
    LazyLock::new(|| Mutex::new(OverlayContent::default()));

/// 主窗口 label：与 `tauri.conf.json` 里 `app.windows[0]` 一致。
#[cfg(windows)]
const MAIN_LABEL: &str = "main";
/// 悬浮窗 label：重复开启时先销毁同名窗口。
const OVERLAY_LABEL: &str = "interview-overlay";

/* ---------- 悬浮窗内容接口 ---------- */

/// 悬浮窗里的一块内容。刻意不做 HTML：后续内容来自智能体，
/// 直接渲染富文本等于把注入权交给模型输出。
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum OverlayBlock {
    Heading { text: String },
    Text { text: String },
    Bullets { items: Vec<String> },
    Code { lang: Option<String>, text: String },
    Divider,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct OverlayContent {
    pub title: Option<String>,
    /// jade | amber | cinnabar，缺省 jade
    pub accent: Option<String>,
    #[serde(default)]
    pub blocks: Vec<OverlayBlock>,
}

const MAX_BLOCKS: usize = 40;
const MAX_BLOCK_CHARS: usize = 4000;

/// 内容体检：挡住异常巨大的载荷，避免把悬浮窗渲染线程拖死。
fn validate_content(content: &OverlayContent) -> Result<()> {
    if content.blocks.len() > MAX_BLOCKS {
        return Err(AppError::Overlay(format!(
            "悬浮窗内容块过多（{} > {MAX_BLOCKS}）",
            content.blocks.len()
        )));
    }
    for block in &content.blocks {
        let too_long = match block {
            OverlayBlock::Heading { text }
            | OverlayBlock::Text { text }
            | OverlayBlock::Code { text, .. } => text.chars().count() > MAX_BLOCK_CHARS,
            OverlayBlock::Bullets { items } => {
                items.iter().any(|it| it.chars().count() > MAX_BLOCK_CHARS)
            }
            OverlayBlock::Divider => false,
        };
        if too_long {
            return Err(AppError::Overlay(format!(
                "悬浮窗内容单块超过 {MAX_BLOCK_CHARS} 字"
            )));
        }
    }
    Ok(())
}

/// 供后续「面试助手智能体」直接调用的入口（Rust 内部，不走 IPC）。
pub fn push_overlay(app: &AppHandle, content: OverlayContent) -> Result<()> {
    validate_content(&content)?;
    {
        let mut guard = CONTENT.lock().unwrap_or_else(|e| e.into_inner());
        *guard = content.clone();
    }
    #[cfg(windows)]
    {
        // 悬浮窗没开时发事件只会丢，不算错误：内容已经存下来了，
        // 下次建窗时前端会通过 interview_overlay_content 补拉。
        if let Err(e) = app.emit_to(OVERLAY_LABEL, "interview://content", content) {
            crate::diag::log("interview", &format!("推送悬浮窗内容失败: {e}"));
        }
    }
    #[cfg(not(windows))]
    let _ = app;
    Ok(())
}

/// 推送结构化内容到悬浮窗（智能体/调试自检用）。
#[tauri::command]
pub fn interview_overlay_push(app: AppHandle, content: OverlayContent) -> Result<()> {
    push_overlay(&app, content)
}

/// 清空悬浮窗内容，回到占位文案。
#[tauri::command]
pub fn interview_overlay_clear(app: AppHandle) -> Result<()> {
    push_overlay(&app, OverlayContent::default())
}

/// 悬浮窗挂载时补拉当前内容（避免建窗瞬间错过事件）。
#[tauri::command]
pub fn interview_overlay_content() -> Result<OverlayContent> {
    Ok(CONTENT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone())
}

/* ---------- 防录屏截屏 ---------- */

fn capture_guard_label() -> String {
    match CAPTURE_MODE.load(Ordering::SeqCst) {
        1 => "exclude".into(),
        2 => "black".into(),
        _ => "off".into(),
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct InterviewStatus {
    /// 助手是否运行中（悬浮窗存在）
    pub active: bool,
    /// 主窗口是否可见
    pub console_visible: bool,
    /// 防录屏实际生效的模式：exclude / black / off
    pub capture_guard: String,
    /// 用户开关偏好。悬浮窗没开时 `capture_guard` 是 off，
    /// 但控制台的开关仍要显示「想开」还是「想关」。
    pub capture_guard_pref: bool,
}

/// 读取助手状态。不触发任何窗口操作，供控制台进入页面时自检。
#[tauri::command]
pub fn interview_status() -> Result<InterviewStatus> {
    Ok(InterviewStatus {
        active: backend::active(),
        console_visible: backend::console_visible(),
        capture_guard: capture_guard_label(),
        capture_guard_pref: CAPTURE_GUARD.load(Ordering::SeqCst),
    })
}

/// 开关防录屏：对当前悬浮窗立即生效，并回读实际模式。
///
/// `WDA_EXCLUDEFROMCAPTURE` 需要 Win10 2004+；系统不认时退到
/// `WDA_MONITOR`（录制里是黑块）。两种都失败就如实报错，不当成功。
#[tauri::command]
pub fn interview_set_capture_guard(app: AppHandle, on: bool) -> Result<InterviewStatus> {
    CAPTURE_GUARD.store(on, Ordering::SeqCst);
    #[cfg(windows)]
    {
        if app.get_webview_window(OVERLAY_LABEL).is_some() {
            apply_capture_guard(&app, on)?;
        } else {
            // 悬浮窗还没开：只记开关，下次建窗时套用
            CAPTURE_MODE.store(0, Ordering::SeqCst);
        }
    }
    #[cfg(not(windows))]
    let _ = &app;
    Ok(InterviewStatus {
        active: backend::active(),
        console_visible: backend::console_visible(),
        capture_guard: capture_guard_label(),
        capture_guard_pref: CAPTURE_GUARD.load(Ordering::SeqCst),
    })
}

/// 子窗口回调：给 WebView2 内部的渲染窗口也打上同一个亲和性。
///
/// 对顶层窗口设置 WDA 通常会被 DWM 级联到子窗口，但这不是文档承诺的行为。
/// WebView2 的实际画面画在 `Chrome_WidgetWin_0` 这类子窗口里，逐个补一遍
/// 才算确定覆盖；单个子窗口失败不影响整体（顶层成功已构成主保障）。
#[cfg(windows)]
unsafe extern "system" fn apply_affinity_child(
    hwnd: windows::Win32::Foundation::HWND,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::core::BOOL {
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowDisplayAffinity, WINDOW_DISPLAY_AFFINITY,
    };
    let value = WINDOW_DISPLAY_AFFINITY(lparam.0 as u32);
    let _ = unsafe { SetWindowDisplayAffinity(hwnd, value) };
    // 返回 TRUE 继续枚举剩下的兄弟窗口
    windows::core::BOOL(1)
}

/// 把显示亲和性打到悬浮窗句柄上，并回读校验。
#[cfg(windows)]
fn apply_capture_guard(app: &AppHandle, on: bool) -> Result<()> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, GetWindowDisplayAffinity, SetWindowDisplayAffinity,
        WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR, WDA_NONE,
    };

    let win = app
        .get_webview_window(OVERLAY_LABEL)
        .ok_or_else(|| AppError::Overlay("找不到悬浮窗".into()))?;
    let raw = win
        .hwnd()
        .map_err(|e| AppError::Overlay(format!("读取悬浮窗句柄失败: {e}")))?;
    let hwnd = HWND(raw.0 as *mut core::ffi::c_void);

    if !on {
        unsafe {
            SetWindowDisplayAffinity(hwnd, WDA_NONE)
                .map_err(|e| AppError::Overlay(format!("关闭防录屏失败: {e}")))?;
            // 子窗口一并放开，否则 WebView2 的内容仍处于被排除状态
            let _ = EnumChildWindows(
                Some(hwnd),
                Some(apply_affinity_child),
                LPARAM(WDA_NONE.0 as isize),
            );
        }
        CAPTURE_MODE.store(0, Ordering::SeqCst);
        crate::diag::log("interview", "防录屏已关闭");
        return Ok(());
    }

    let mut mode = 1u8;
    unsafe {
        if let Err(e) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
            // 旧系统（< Win10 2004）不认这个值，退到「录制里是黑块」
            crate::diag::log(
                "interview",
                &format!("WDA_EXCLUDEFROMCAPTURE 不可用（{e}），改用 WDA_MONITOR"),
            );
            SetWindowDisplayAffinity(hwnd, WDA_MONITOR)
                .map_err(|e2| AppError::Overlay(format!("开启防录屏失败: {e2}")))?;
            mode = 2;
        }
        // WebView2 的渲染内容在子窗口里，逐个补上同一模式
        let affinity = if mode == 2 {
            WDA_MONITOR.0
        } else {
            WDA_EXCLUDEFROMCAPTURE.0
        };
        let _ = EnumChildWindows(
            Some(hwnd),
            Some(apply_affinity_child),
            LPARAM(affinity as isize),
        );
    }

    // 回读：SetWindowDisplayAffinity 返回成功不代表系统真的生效
    let mut current: u32 = 0;
    unsafe {
        GetWindowDisplayAffinity(hwnd, &mut current)
            .map_err(|e| AppError::Overlay(format!("回读防录屏状态失败: {e}")))?;
    }
    CAPTURE_MODE.store(mode, Ordering::SeqCst);
    crate::diag::log(
        "interview",
        &format!(
            "防录屏已开启：{}（回读 {:#x}）",
            if mode == 1 { "exclude" } else { "black" },
            current
        ),
    );
    Ok(())
}

/// 打开助手：建悬浮窗（成功后才继续）→ 起键盘钩子 → 隐藏主窗口。
///
/// 任一步失败都直接返回错误，**不会**先把主窗口藏起来，
/// 避免出现「所有窗口都没了、又没有悬浮窗」的死局。
///
/// 必须是 async 命令：同步命令在 Tauri 主线程上执行，而
/// `WebviewWindowBuilder::build()` 内部要把建窗请求投递给事件循环并等结果，
/// 主线程正卡在命令里 → 事件循环没人跑 → 整个界面死锁（表现为点击后无响应、
/// 日志一行都不出）。
#[tauri::command]
pub async fn interview_start(app: AppHandle) -> Result<()> {
    crate::user_auth::ensure_feature_access(&app, crate::entitlement::Feature::Interview).await?;
    backend::start(&app).await
}

/// 重新隐藏主窗口：Esc 唤回后想再回到「桌面只剩悬浮窗」的状态时用。
#[tauri::command]
pub async fn interview_hide(app: AppHandle) -> Result<()> {
    backend::hide(&app).await
}

/// 关闭助手：销毁悬浮窗、卸载键盘钩子、恢复主窗口与任务栏图标。
#[tauri::command]
pub async fn interview_stop(app: AppHandle) -> Result<()> {
    backend::stop(&app).await
}

/// 透明的悬浮窗：窗口本身不画任何东西，内容全部由页面自己渲染。
///
/// `visible(false)` 建出来后立刻设穿透、算位置，最后才 `show`，
/// 否则会先闪一下白色空窗再变成半透明。
#[cfg(windows)]
fn create_overlay(app: &AppHandle) -> Result<tauri::WebviewWindow> {
    use tauri::{LogicalPosition, LogicalSize, WebviewUrl, WebviewWindowBuilder};

    if let Some(old) = app.get_webview_window(OVERLAY_LABEL) {
        // 上一个实例没关干净：直接销毁，后面重建
        let _ = old.destroy();
    }
    let builder = WebviewWindowBuilder::new(
        app,
        OVERLAY_LABEL,
        WebviewUrl::App("index.html".into()),
    )
    .title("远程面试助手")
    // 半透明：窗口背景透明，面板的 rgba 由前端画
    .transparent(true)
    // 无标题栏、无边框、不可缩放
    .decorations(false)
    .resizable(false)
    // 置顶 + 不占任务栏 + 不抢焦点 + 无阴影
    .always_on_top(true)
    .skip_taskbar(true)
    .focused(false)
    .shadow(false)
    .visible(false)
    // 前端靠这个标记只渲染悬浮内容，不挂 App / UpdateGate
    .initialization_script("window.__interviewOverlay = true;");
    let win = builder
        .build()
        .map_err(|e| AppError::Overlay(format!("创建悬浮窗失败: {e}")))?;
    crate::diag::log("interview", "悬浮窗窗口已建出，计算居中尺寸");

    // 尺寸与位置：主显示器工作区宽高各 60%，居中
    let monitor = win
        .primary_monitor()
        .map_err(|e| AppError::Overlay(format!("读取显示器信息失败: {e}")))?
        .ok_or_else(|| AppError::Overlay("没有可用的显示器".into()))?;
    let scale = if monitor.scale_factor() > 0.0 {
        monitor.scale_factor()
    } else {
        1.0
    };
    let screen = monitor.size().to_logical::<f64>(scale);
    let origin = monitor.position().to_logical::<f64>(scale);
    if screen.width < 200.0 || screen.height < 200.0 {
        return Err(AppError::Overlay("显示器尺寸异常，无法放置悬浮窗".into()));
    }
    let width = screen.width * 0.6;
    let height = screen.height * 0.6;
    let x = origin.x + (screen.width - width) / 2.0;
    let y = origin.y + (screen.height - height) / 2.0;
    win.set_size(LogicalSize::new(width, height))
        .map_err(|e| AppError::Overlay(format!("设置悬浮窗尺寸失败: {e}")))?;
    win.set_position(LogicalPosition::new(x, y))
        .map_err(|e| AppError::Overlay(format!("设置悬浮窗位置失败: {e}")))?;
    crate::diag::log(
        "interview",
        &format!(
            "悬浮窗 {:.0}×{:.0} @ ({:.0},{:.0})，屏幕 {:.0}×{:.0}（缩放 {:.2}）",
            width, height, x, y, screen.width, screen.height, scale
        ),
    );
    // 全穿透：鼠标事件直接落到下层窗口，悬浮窗自己永远收不到点击
    win.set_ignore_cursor_events(true)
        .map_err(|e| AppError::Overlay(format!("设置悬浮窗穿透失败: {e}")))?;
    // 先套防录屏、再显示：反过来会留下 show 与设置之间那一瞬被捕获的窗口期
    if CAPTURE_GUARD.load(Ordering::SeqCst) {
        apply_capture_guard(app, true)?;
    }
    non_activating_show(&win)?;

    // WebView2 的子窗口可能在建窗后才陆续创建，延时再扫一遍，
    // 保证后到的渲染窗口也被打上亲和性
    if CAPTURE_GUARD.load(Ordering::SeqCst) {
        let app_late = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1200));
            if CAPTURE_GUARD.load(Ordering::SeqCst) {
                let _ = apply_capture_guard(&app_late, true);
            }
        });
    }
    crate::diag::log("interview", "悬浮窗已显示（半透明 + 全穿透 + 不抢焦点）");
    Ok(win)
}

/// 显示悬浮窗但不激活它。
///
/// `WebviewWindow::show()` 底层是 `ShowWindow(SW_SHOW)`，Windows 会把前台焦点
/// 切到这个窗口上。悬浮窗是透明的，用户看不见焦点去了哪，结果就是在面试软件里
/// 打不了字——所有按键都被透明窗口吃掉。正确做法是打上 `WS_EX_NOACTIVATE`
/// 并用 `SWP_NOACTIVATE` 显示，让它成为一个纯 HUD：不抢焦点、不进 Alt+Tab。
#[cfg(windows)]
pub(crate) fn non_activating_show(win: &tauri::WebviewWindow) -> Result<()> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };

    let raw = win
        .hwnd()
        .map_err(|e| AppError::Overlay(format!("读取悬浮窗句柄失败: {e}")))?;
    let hwnd = HWND(raw.0 as *mut core::ffi::c_void);
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            ex | (WS_EX_NOACTIVATE.0 as isize) | (WS_EX_TOOLWINDOW.0 as isize),
        );
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
        .map_err(|e| AppError::Overlay(format!("显示悬浮窗失败: {e}")))?;
    }
    Ok(())
}

/// Windows 实现：悬浮窗 + 键盘钩子 + 主窗口显隐。
#[cfg(windows)]
mod imp {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use tauri::{AppHandle, Emitter, Manager};
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetMessageW, KBDLLHOOKSTRUCT, MSG, PostThreadMessageW, SetWindowsHookExW,
        UnhookWindowsHookEx, HC_ACTION, WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN,
    };

    use super::{create_overlay, ACTIVE, CONSOLE_VISIBLE, MAIN_LABEL, OVERLAY_LABEL};
    use crate::error::{AppError, Result};

    /// Esc 的虚拟键码（`VK_ESCAPE`；不为此单独开 KeyboardAndMouse feature）
    const VK_ESCAPE: u32 = 0x1B;
    /// 相邻两次 Esc 的最大间隔：超过就重新计数
    const ESC_GAP_MS: u64 = 600;
    /// 连按多少次把主窗口叫回来
    const ESC_HITS: u32 = 5;

    /// 进程内唯一的 AppHandle（钩子回调拿不到参数，只能从静态里取）
    static APP: OnceLock<AppHandle> = OnceLock::new();
    /// 钩子所在线程 id：卸载时 PostThreadMessage(WM_QUIT) 用它退出消息循环
    static HOOK_TID: AtomicU32 = AtomicU32::new(0);
    /// 钩子线程句柄：保证 stop 时线程确实退出，避免钩子残留
    static HOOK_JOIN: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
    /// 计时基准（单调时钟，不受系统时间调整影响）
    static CLOCK: OnceLock<Instant> = OnceLock::new();
    /// 上一次 Esc 的时间戳（毫秒，相对 CLOCK）
    static LAST_MS: AtomicU64 = AtomicU64::new(0);
    /// 当前连击计数
    static HITS: AtomicU32 = AtomicU32::new(0);

    pub(super) fn active() -> bool {
        ACTIVE.load(Ordering::SeqCst)
    }

    pub(super) fn console_visible() -> bool {
        CONSOLE_VISIBLE.load(Ordering::SeqCst)
    }

    pub(super) async fn start(app: &AppHandle) -> Result<()> {
        if ACTIVE.load(Ordering::SeqCst) {
            return Ok(());
        }
        APP.get_or_init(|| app.clone());
        crate::diag::log("interview", "开启请求：准备创建悬浮窗");
        // 先建悬浮窗：失败就什么都不动，主窗口还在原处
        create_overlay(app)?;
        crate::diag::log("interview", "悬浮窗已创建，开始安装 Esc 监听");
        // 钩子失败也不能留一个「只藏窗口、无法唤回」的状态
        if let Err(e) = install_hook() {
            close_overlay(app);
            return Err(e);
        }
        if let Err(e) = hide(app).await {
            uninstall_hook();
            close_overlay(app);
            return Err(e);
        }
        ACTIVE.store(true, Ordering::SeqCst);
        crate::diag::log("interview", "助手已开启：主窗口收起，悬浮窗已就位");
        Ok(())
    }

    pub(super) async fn hide(app: &AppHandle) -> Result<()> {
        let win = app
            .get_webview_window(MAIN_LABEL)
            .ok_or_else(|| AppError::Overlay("找不到主窗口".into()))?;
        win.hide()
            .map_err(|e| AppError::Overlay(format!("隐藏主窗口失败: {e}")))?;
        // 隐藏之后任务栏按钮通常会消失，这里再显式跳过任务栏，
        // 防止某些系统版本在 Alt+Tab 里留下一个空白项
        win.set_skip_taskbar(true)
            .map_err(|e| AppError::Overlay(format!("设置任务栏隐藏失败: {e}")))?;
        CONSOLE_VISIBLE.store(false, Ordering::SeqCst);
        Ok(())
    }

    pub(super) fn restore(app: &AppHandle) -> Result<()> {
        let win = app
            .get_webview_window(MAIN_LABEL)
            .ok_or_else(|| AppError::Overlay("找不到主窗口".into()))?;
        win.set_skip_taskbar(false)
            .map_err(|e| AppError::Overlay(format!("恢复任务栏图标失败: {e}")))?;
        win.show()
            .map_err(|e| AppError::Overlay(format!("显示主窗口失败: {e}")))?;
        let _ = win.unminimize();
        let _ = win.set_focus();
        CONSOLE_VISIBLE.store(true, Ordering::SeqCst);
        Ok(())
    }

    pub(super) async fn stop(app: &AppHandle) -> Result<()> {
        uninstall_hook();
        close_overlay(app);
        ACTIVE.store(false, Ordering::SeqCst);
        // 关闭助手必须让用户能回到主界面；这一步失败也要如实报错
        restore(app)?;
        crate::diag::log("interview", "助手已关闭：悬浮窗销毁，主窗口恢复");
        Ok(())
    }

    fn close_overlay(app: &AppHandle) {
        if let Some(win) = app.get_webview_window(OVERLAY_LABEL) {
            if let Err(e) = win.destroy() {
                crate::diag::log("interview", &format!("销毁悬浮窗失败: {e}"));
            }
        }
    }

    /// 底层键盘钩子：只观察，不拦截。
    ///
    /// 必须始终 `CallNextHookEx`，否则整个系统的 Esc 都会被吞掉。
    unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            if code == HC_ACTION as i32 {
                let msg = wparam.0 as u32;
                if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                    let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                    if kb.vkCode == VK_ESCAPE {
                        on_escape();
                    }
                }
            }
            CallNextHookEx(None, code, wparam, lparam)
        }
    }

    /// 记录一次 Esc；凑够 5 次就唤回主窗口。
    fn on_escape() {
        if !ACTIVE.load(Ordering::SeqCst) {
            return;
        }
        let now = CLOCK.get_or_init(Instant::now).elapsed().as_millis() as u64;
        let last = LAST_MS.swap(now, Ordering::SeqCst);
        let hits = if now.saturating_sub(last) > ESC_GAP_MS {
            1
        } else {
            HITS.load(Ordering::SeqCst).saturating_add(1)
        };
        HITS.store(hits, Ordering::SeqCst);
        if hits < ESC_HITS {
            return;
        }
        HITS.store(0, Ordering::SeqCst);
        let Some(app) = APP.get().cloned() else {
            return;
        };
        // 窗口操作只能在主线程：钩子线程只负责投递
        let _ = app.clone().run_on_main_thread(move || {
            if let Err(e) = restore(&app) {
                crate::diag::log("interview", &format!("Esc 唤回主窗口失败: {e}"));
            }
            let _ = app.emit("interview://restored", ());
        });
    }

    /// 起独立线程装钩子；装成功才返回 Ok。
    ///
    /// 钩子回调跑在安装它的线程上，所以这个线程必须进消息循环，
    /// 否则回调永远不会被投递。
    fn install_hook() -> Result<()> {
        {
            let slot = HOOK_JOIN.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_some() {
                return Ok(());
            }
        }
        let (tx, rx) = std::sync::mpsc::channel::<std::result::Result<(), String>>();
        let handle = std::thread::Builder::new()
            .name("interview-esc-hook".into())
            .spawn(move || {
                let hook = match unsafe {
                    SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), None, 0)
                } {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = tx.send(Err(format!("安装键盘钩子失败: {e}")));
                        return;
                    }
                };
                HOOK_TID.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
                let _ = tx.send(Ok(()));
                let mut msg = MSG::default();
                // GetMessageW: 0 = WM_QUIT，-1 = 出错；两者都退出
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {}
                unsafe {
                    let _ = UnhookWindowsHookEx(hook);
                }
                HOOK_TID.store(0, Ordering::SeqCst);
            })
            .map_err(|e| AppError::Overlay(format!("启动键盘监听线程失败: {e}")))?;
        // 先登记线程再等结果：即使后面超时，stop/错误收尾也能 join 到它，不会漏线程
        *HOOK_JOIN.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);

        match rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => {
                // 上一轮残留的计数不能带进来：从 0 开始，第一次 Esc 才算第 1 下
                HITS.store(0, Ordering::SeqCst);
                LAST_MS.store(0, Ordering::SeqCst);
                crate::diag::log("interview", "Esc 连击监听已就绪（5 次唤回主窗口）");
                Ok(())
            }
            Ok(Err(e)) => {
                // 线程已自行返回，这里 join 立即完成
                uninstall_hook();
                Err(AppError::Overlay(e))
            }
            Err(_) => {
                uninstall_hook();
                Err(AppError::Overlay("键盘钩子安装超时".into()))
            }
        }
    }

    fn uninstall_hook() {
        let tid = HOOK_TID.load(Ordering::SeqCst);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        let handle = HOOK_JOIN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(h) = handle {
            // 线程收到 WM_QUIT 后会先 UnhookWindowsHookEx 再退出，这里等它收尾
            let _ = h.join();
        }
        HOOK_TID.store(0, Ordering::SeqCst);
    }
}

/// 非 Windows 桌面：显式不支持，不提供降级实现。
#[cfg(not(windows))]
mod imp {
    use std::sync::atomic::Ordering;

    use tauri::AppHandle;

    use crate::error::{AppError, Result};

    fn unsupported() -> AppError {
        AppError::Platform("远程面试助手仅支持 Windows 桌面端".into())
    }

    pub(super) fn active() -> bool {
        super::ACTIVE.load(Ordering::SeqCst)
    }

    pub(super) fn console_visible() -> bool {
        super::CONSOLE_VISIBLE.load(Ordering::SeqCst)
    }

    pub(super) async fn start(_: &AppHandle) -> Result<()> {
        Err(unsupported())
    }

    pub(super) async fn hide(_: &AppHandle) -> Result<()> {
        Err(unsupported())
    }

    pub(super) async fn stop(_: &AppHandle) -> Result<()> {
        Err(unsupported())
    }
}

use imp as backend;
