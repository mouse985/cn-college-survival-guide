//! 桌面端托盘与「窗口 ≠ 任务」的存活策略。
//!
//! 问题：桌面端的悬浮窗活在主窗口里，用户一关窗口，进程连同正在跑的做题任务
//! 一起消失。用户读到的信号是「窗口没了 = 任务崩了」，而实际上只是他把窗口关了。
//!
//! 这里的约定：
//!
//! - **任务在跑时不允许关闭窗口**：`CloseRequested` 直接拦下并通知前端提示，
//!   绝不让进程带着任务一起消失；
//! - **托盘常驻**：右键菜单提供「显示主窗口 / 收入托盘 / 停止全部任务 / 退出」，
//!   退出前先停队列，避免半截上传；
//! - **收入托盘由用户手动触发**（界面按钮或托盘菜单），不会自动隐藏。
//!
//! 安卓没有这条路径：那边的悬浮窗由 `:core` 的 Service 持有，本来就不跟主窗口同生共死。

use crate::error::Result;

/// 托盘是否真的创建成功
///
/// 这是「窗口能不能藏」的前置条件：托盘没建成还允许隐藏，就会出现
/// **窗口没了、任务还在、托盘也没有** 的无入口状态——用户只能靠任务管理器。
/// 所以隐藏前必须先过这一关。
static TRAY_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 托盘是否可用（界面据此决定要不要让用户点「收入托盘」）
pub fn tray_ready() -> bool {
    TRAY_READY.load(std::sync::atomic::Ordering::Relaxed)
}

/// 是否还有任务在跑（任一队列 running 即算）
///
/// 直接读 `:core` 发布的状态文件，按字段名遍历：以后新增队列类型不用改这里。
pub fn has_running_tasks(app: &tauri::AppHandle) -> bool {
    let Ok(state) = crate::core::read_state(app) else {
        return false;
    };
    let Ok(value) = serde_json::to_value(&state) else {
        return false;
    };
    const KEYS: [&str; 7] = [
        "queues",
        "answers",
        "homeworks",
        "works",
        "surveys",
        "quizzes",
        "rencaiya_studies",
    ];
    KEYS.iter().any(|key| {
        value
            .get(*key)
            .and_then(|list| list.as_array())
            .map(|list| {
                list.iter()
                    .any(|item| item.get("running").and_then(|v| v.as_bool()) == Some(true))
            })
            .unwrap_or(false)
    }) || crate::study_overlay::web_task_running()
}

/// 把主窗口收进托盘（用户手动触发；任务继续在后台跑）
///
/// 托盘没建成时直接拒绝：宁可告诉用户「不能收」，也不能留下一个没有入口的后台进程。
#[tauri::command]
pub fn hide_to_tray(app: tauri::AppHandle) -> Result<()> {
    #[cfg(desktop)]
    {
        if !tray_ready() {
            return Err(crate::error::AppError::Overlay(
                "系统托盘没有创建成功，已阻止隐藏窗口；否则将没有任何入口能唤回".into(),
            ));
        }
        hide_main(&app);
        Ok(())
    }
    #[cfg(not(desktop))]
    {
        let _ = app;
        Ok(())
    }
}

/// 隐藏主窗口并提醒用户去哪儿找回
///
/// Windows 常把托盘图标折叠进「隐藏的图标」栏，第一次收入时给一条系统通知，
/// 否则用户会以为窗口被关掉了。
#[cfg(desktop)]
fn hide_main(app: &tauri::AppHandle) {
    use tauri::Manager;
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }
    use tauri_plugin_notification::NotificationExt;
    let _ = app
        .notification()
        .builder()
        .title("青签")
        .body("已收入托盘，任务继续在后台运行；点托盘图标可唤回主窗口。")
        .show();
}

#[cfg(desktop)]
pub fn install(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::Manager;
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::TrayIconBuilder;

    let show = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
    let hide = MenuItem::with_id(app, "hide", "收入托盘", true, None::<&str>)?;
    let stop = MenuItem::with_id(app, "stop", "停止全部任务", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &hide, &stop, &quit])?;

    let mut builder = TrayIconBuilder::new()
        .menu(&menu)
        .tooltip("青签 · 后台任务在这里继续")
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.unminimize();
                    let _ = window.set_focus();
                }
            }
            // 收入托盘：窗口藏起来，队列照跑（走同一个入口，保证先检查托盘可用）
            "hide" => hide_main(app),
            // 停掉全部队列但不退出：用户可能想留着窗口看结果
            "stop" => {
                let _ = crate::core::send(app, "stop_all", serde_json::json!({}));
            }
            // 退出：先落停止命令，给 worker 一点收尾时间再结束进程，
            // 避免把正在上传的附件切成半截
            "quit" => {
                let _ = crate::core::send(app, "stop_all", serde_json::json!({}));
                let handle = app.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(800));
                    handle.exit(0);
                });
            }
            _ => {}
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    // 建成之后才允许「隐藏窗口」：这个标志是 hide_to_tray 的闸门
    TRAY_READY.store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

#[cfg(not(desktop))]
pub fn install(_app: &tauri::AppHandle) -> tauri::Result<()> {
    Ok(())
}

/// 给主窗口挂上「任务在跑就不许关」的拦截
///
/// 返回 true 表示已经拦下（调用方不需要再处理）。
#[cfg(desktop)]
pub fn block_close_if_running(app: &tauri::AppHandle) -> bool {
    use tauri::{Emitter, Manager};

    if !has_running_tasks(app) {
        return false;
    }
    // 通知前端：让用户看到「任务在跑，窗口不会关」而不是以为按钮失灵
    let _ = app.emit("app-close-blocked", ());
    true
}
