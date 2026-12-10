//! PC 端答题系统悬浮窗（`watch-overlay` 独立窗口）。
//!
//! 旧方案是主窗口里的 DOM 悬浮窗（WatchFloat）：被软件窗口框住、拖不出去、
//! 不置顶于其他软件之上。这里升级成第二个 Tauri 窗口——透明、无边框、置顶、
//! 不占任务栏，可以拖到屏幕任意位置（复用面试助手 `interview.rs` 已验证的建窗模式）。
//!
//! ## 强链接（悬浮窗存在 ⇔ 任务在进行）
//!
//! 对账线程每秒核对一次 `desktop_tray::has_running_tasks`（与主窗口关闭拦截
//! 同一个判定源）：
//!
//! - 任务在跑、窗口不存在 → 建窗显示；
//! - 任务全部结束、窗口还在 → 给窗口发 `watch-overlay-done`，
//!   由前端展示完成态后调用 `watch_overlay_close` 自毁；
//! - 用户对悬浮窗 Alt+F4：任务在跑时 `CloseRequested` 被拦下——
//!   窗口消失只应该发生在任务真正结束之后。
//!
//! 安卓没有这条路径：那边的悬浮窗由 `:core` 的 Service 持有（`StudyOverlayService`）。
use crate::error::Result;

/// 悬浮窗窗口的 label；capability（`capabilities/watch-overlay.json`）按它授权
#[cfg(windows)]
const LABEL: &str = "watch-overlay";

/// 建出悬浮窗窗口。
///
/// 照抄 `interview.rs::create_overlay` 的防白闪顺序：`visible(false)` 建窗 →
/// 设尺寸位置 → 最后才显示。答题悬浮窗要接收鼠标交互（按钮可点），
/// 所以不做全穿透；`non_activating_show` 打上 `WS_EX_NOACTIVATE`，
/// 不抢用户正在打字的窗口的焦点，鼠标点击不受影响。
#[cfg(windows)]
fn create(app: &tauri::AppHandle) -> Result<()> {
    use tauri::{LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindowBuilder};

    if let Some(old) = app.get_webview_window(LABEL) {
        // 上一个实例没关干净（正常不该发生）：直接销毁，后面重建
        let _ = old.destroy();
    }
    let builder = WebviewWindowBuilder::new(
        app,
        LABEL,
        WebviewUrl::App("index.html".into()),
    )
    .title("青签 · 任务悬浮窗")
    // 半透明：窗口背景透明，卡片的圆角与阴影由前端画
    .transparent(true)
    // 无标题栏、无边框、不可缩放（mini/卡片两档尺寸由前端命令切换）
    .decorations(false)
    .resizable(false)
    // 置顶 + 不占任务栏 + 不抢焦点 + 无阴影
    .always_on_top(true)
    .skip_taskbar(true)
    .focused(false)
    .shadow(false)
    .visible(false)
    // 前端靠这个标记只渲染悬浮内容，不挂 App / UpdateGate
    .initialization_script("window.__watchOverlay = true;");
    let win = builder
        .build()
        .map_err(|e| crate::error::AppError::Overlay(format!("创建任务悬浮窗失败: {e}")))?;

    // Alt+F4 / 系统关窗：任务在跑就拦下（与主窗口 block_close_if_running 同一策略）
    let handler = app.clone();
    win.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            if crate::desktop_tray::has_running_tasks(&handler) {
                api.prevent_close();
            }
        }
    });

    // 默认位置：主显示器右下角。用户拖过之后前端会把位置存进 localStorage，
    // 挂载时自己恢复（窗口是新 WebView 实例，但同源共享同一个 localStorage）
    let monitor = win
        .primary_monitor()
        .map_err(|e| crate::error::AppError::Overlay(format!("读取显示器信息失败: {e}")))?
        .ok_or_else(|| crate::error::AppError::Overlay("没有可用的显示器".into()))?;
    let scale = if monitor.scale_factor() > 0.0 {
        monitor.scale_factor()
    } else {
        1.0
    };
    let screen = monitor.size().to_logical::<f64>(scale);
    let origin = monitor.position().to_logical::<f64>(scale);
    if screen.width < 320.0 || screen.height < 440.0 {
        return Err(crate::error::AppError::Overlay(
            "显示器尺寸异常，无法放置悬浮窗".into(),
        ));
    }
    // 卡片 300×420 逻辑像素，与 styles.css 的 .watch-float 同源
    let width = 300.0_f64;
    let height = 420.0_f64;
    let x = (origin.x + screen.width - width - 24.0).max(origin.x);
    let y = (origin.y + screen.height - height - 24.0).max(origin.y);
    win.set_size(LogicalSize::new(width, height))
        .map_err(|e| crate::error::AppError::Overlay(format!("设置悬浮窗尺寸失败: {e}")))?;
    win.set_position(LogicalPosition::new(x, y))
        .map_err(|e| crate::error::AppError::Overlay(format!("设置悬浮窗位置失败: {e}")))?;
    crate::interview::non_activating_show(&win)?;
    crate::diag::log(
        "watch",
        &format!(
            "任务悬浮窗已显示 {:.0}×{:.0} @ ({:.0},{:.0})（缩放 {:.2}）",
            width, height, x, y, scale
        ),
    );
    Ok(())
}

/// 启动对账线程：每秒核对「任务在跑 ↔ 悬浮窗在」。
#[cfg(windows)]
pub fn install(app: &tauri::AppHandle) {
    use tauri::{Emitter, Manager};
    let app = app.clone();
    std::thread::spawn(move || loop {
        let running = crate::desktop_tray::has_running_tasks(&app);
        let exists = app.get_webview_window(LABEL).is_some();
        if running {
            if !exists {
                if let Err(e) = create(&app) {
                    crate::diag::log("watch", &format!("对账建窗失败: {e}"));
                }
            }
        } else if exists {
            // 任务收尾：让窗口自己展示完成态后调用 watch_overlay_close 关掉。
            // 重复发没有副作用，前端 setDone(true) 是幂等的。
            let _ = app.emit_to(LABEL, "watch-overlay-done", ());
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    });
}

#[cfg(not(windows))]
pub fn install(_app: &tauri::AppHandle) {}

/// 任务是否还在跑（悬浮窗前端在收口前自查，避免误关）
#[tauri::command]
pub fn watch_tasks_running(app: tauri::AppHandle) -> bool {
    #[cfg(windows)]
    {
        crate::desktop_tray::has_running_tasks(&app)
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        false
    }
}

/// 关闭任务悬浮窗。
///
/// 只允许在任务全部结束后调用：任务在跑时静默拒绝——这不是兜底，
/// 而是和 Alt+F4 拦截同一个判定（`has_running_tasks`）的双端一致性。
/// 用 `destroy` 而不是 `close`：close 会走 CloseRequested 拦截路径，
/// destroy 绕开事件直接销毁，收口干净。
#[tauri::command]
pub fn watch_overlay_close(app: tauri::AppHandle) -> Result<()> {
    #[cfg(windows)]
    {
        use tauri::Manager;
        if crate::desktop_tray::has_running_tasks(&app) {
            // 强链接：任务还在跑，窗口不许消失
            return Ok(());
        }
        if let Some(win) = app.get_webview_window(LABEL) {
            let _ = win.destroy();
            crate::diag::log("watch", "任务悬浮窗已关闭");
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Ok(())
    }
}
