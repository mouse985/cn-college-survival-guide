pub mod agent;
/// 下一代做题智能体（并行开发，未接入业务；验收后替换 `agent`）
pub mod agent_next;
/// 主控智能体（开发中，未接入业务；设计见 `docs/主控智能体-设计.md`）
pub mod control;
/// 智能体工具的执行宿主：Android 上跑在 `:agent` 一次性进程里
#[cfg(target_os = "android")]
mod agent_host;
mod ai_store;
mod answer_queue;
mod api;
mod attest;
mod bilivip;
#[cfg(desktop)]
mod browser;
/// 内置浏览器的「抓包模式」：靠 CDP 的 Network 域把每个请求写成文本日志
mod capture;
mod cms;
mod cmd_accounts;
mod cmd_ai;
mod cmd_courses;
mod cmd_exam;
mod cmd_location;
mod cmd_overlay;
mod cmd_pypkg;
mod cmd_quiz;
mod cmd_rencaiya;
mod cmd_sign;
mod cmd_study;
mod cmd_survey;
mod cmd_tools;
mod cmd_work;
mod cmd_xiaoyuan;
/// 刷课核心：跑在 Android 的 `:core` 独立进程里，靠 JNI 启动、靠文件与主进程通信
mod core;
mod diag;
mod diag_codes;
mod entitlement;
mod error;
mod external_link;
/// 网页窗口里的摄像头替身（底片假流，document-start 注入）。
/// Windows 走 `initialization_script`，安卓把脚本随 Intent 交给原生 Activity，
/// 两边共用同一份底片查找与压缩逻辑，所以这个模块必须全平台编译。
mod facecam;
mod homework_queue;
mod identity;
mod integrity;
/// 远程面试助手：隐藏主窗口 + 全穿透悬浮窗 + Esc 连击唤回（Windows 桌面专属）
mod interview;
mod interview_agent;
mod models;
mod monitor;
/// 通用站点探针（第一期只读）：能力快照 + 题块反推
pub mod site_generic;
/// 统一页面识别：没有站点规则，只有 DOM 结构
pub mod site_detect;
mod permissions;
mod params;
mod platform;
mod queue;
mod queue_store;
mod rencaiya_study;
mod rencaiya_study_core;
mod quiz_queue;
/// 安卓文件桥：系统文件选择器与保存到公共下载目录（Kotlin FileBridgePlugin）；
/// 桌面端为空实现
mod android_files;
/// 安卓校园手写稿数据目录：APK assets 里的数据包首次解压到私有目录；桌面端为空实现
mod xiaoyuan_android;
mod runtime;
mod runtime_policy;
mod secret;
mod session;
mod sign_notify;
mod state;
mod store;
mod study_overlay;
/// 系统级定位能力探测、UAC 提权通道与退出清理框架
pub mod system_location;
mod survey_queue;
mod tasks_gc;
mod tools;
mod txvip;
mod update;
mod user_auth;
mod work_queue;

/// 桌面端托盘与「窗口 ≠ 任务」的存活策略：任务在跑时窗口不许关，
/// 收入托盘由用户手动触发（详见模块注释）
mod desktop_tray;

/// PC 端答题系统悬浮窗（独立置顶窗口），与任务强链接：窗口在 ⇔ 任务在
mod watch_overlay;

use state::AppState;

/// 把 Rust panic 的现场写进诊断日志。
///
/// release 包用的是 `panic = "unwind"`（见 Cargo.toml）：panic 会先经过这里，
/// 把「什么消息 + 哪个文件哪一行」落进 `study_diag.log`，之后才按 Rust 的 ABI 边界
/// 规则终止。安卓端 stderr 没人看得到，不落盘等于没有现场。
///
/// 保留默认 hook：桌面端调试时仍要看到完整回溯。
///
/// 幂等：桌面端 setup 先装一次，`core::start` 里还会再装一次（安卓 `:core` 进程只有那一处）。
/// 重复包装会让同一个 panic 在日志里出现多行，所以这里只允许成功一次。
pub(crate) fn install_panic_hook() {
    static INSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if INSTALLED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "<未知位置>".to_string());
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("<非字符串 panic>");
        diag::log("panic", &format!("{payload} @ {location}"));
        previous(info);
    }));
}

/// 给 WebView2 打开调试端口（常驻能力：人脸替身注入要靠它接进来）
///
/// 放在 `run()` 最前面、任何窗口创建之前——WebView2 的附加参数是在
/// 浏览器进程启动时读环境的，窗口建好之后再设就只对下一次启动生效。
/// 用环境变量而不是 `additional_browser_args`：后者会顶掉 Tauri 的默认参数
/// （`--autoplay-policy=no-user-gesture-required` 等），认证弹窗里的
/// `<video>` 就自动播不起来，取流那一步会卡住。
#[cfg(target_os = "windows")]
fn attach_webview2_debug_port() {
    const KEY: &str = "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS";
    const FLAG: &str = "--remote-debugging-port=9222";
    let current = std::env::var(KEY).unwrap_or_default();
    // 用户自己指定端口就别改，免得把别人的调试器踢掉
    if current.contains("--remote-debugging-port") {
        return;
    }
    let next = if current.trim().is_empty() {
        FLAG.to_string()
    } else {
        format!("{} {}", current.trim(), FLAG)
    };
    // SAFETY: 这里在 main 线程、且在建任何窗口之前调用，还没有别的线程读环境
    unsafe { std::env::set_var(KEY, &next) };
}

/// 主窗口的初始尺寸与位置：按主显示器的可用区域摆一个「够大但不顶满」的窗口。
///
/// 为什么不写死在 `tauri.conf.json`：那里是固定逻辑像素（1100×720），
/// 1366×768 的小本上会压到任务栏，4K 屏上又小得可笑；而每台机器的可用区
/// 都不一样。所以这里读主显示器的物理像素与实际缩放，按比例取尺寸、留边距、
/// 居中摆放，最后用逻辑尺寸写回窗口（Tauri 会按当前缩放换算）。
///
/// 可用区留白：显示器尺寸里含任务栏/程序坞，底下固定让出一点，
/// 免得窗口下边缘被遮住（移动窗口比看不见按钮更烦）。
#[cfg(desktop)]
fn fit_main_window(app: &tauri::AppHandle) {
    use tauri::{LogicalPosition, LogicalSize, Manager};

    /// 窗口四周留白（逻辑像素）
    const MARGIN: f64 = 24.0;
    /// 命中任务栏/程序坞的预留高度（逻辑像素）
    const RESERVED_Y: f64 = 72.0;
    /// 够用就好：再大也只是把空白拉长
    const MAX_W: f64 = 1180.0;
    const MAX_H: f64 = 800.0;
    /// 再小就装不下左侧导航 + 内容区
    const MIN_W: f64 = 920.0;
    const MIN_H: f64 = 600.0;

    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    // primary_monitor 拿不到（无显示器的服务环境）就保持配置里的默认值
    let Ok(Some(monitor)) = window.primary_monitor() else {
        return;
    };
    let scale = if monitor.scale_factor() > 0.0 {
        monitor.scale_factor()
    } else {
        1.0
    };
    let screen = monitor.size().to_logical::<f64>(scale);
    let origin = monitor.position().to_logical::<f64>(scale);
    if screen.width < 200.0 || screen.height < 200.0 {
        return;
    }
    // 可用区：扣掉四周留白与底部预留，再按 90%/92% 取「留白版」尺寸
    let usable_w = (screen.width - MARGIN * 2.0).max(MIN_W);
    let usable_h = (screen.height - RESERVED_Y - MARGIN).max(MIN_H);
    let width = (usable_w * 0.94).clamp(MIN_W, MAX_W).min(usable_w);
    let height = (usable_h * 0.94).clamp(MIN_H, MAX_H).min(usable_h);
    // 居中（相对于该显示器原点，多屏时窗口就落在主屏中央）
    let x = origin.x + ((screen.width - width) / 2.0).max(0.0);
    let y = origin.y + ((usable_h - height) / 2.0).max(0.0);
    let _ = window.set_size(LogicalSize::new(width, height));
    let _ = window.set_position(LogicalPosition::new(x, y));
    // 下限跟上：手动缩小也不能缩到看不见内容
    let _ = window.set_min_size(Some(LogicalSize::new(
        MIN_W.min(width),
        MIN_H.min(height),
    )));
    diag::log(
        "web",
        &format!(
            "主窗口尺寸：{:.0}×{:.0} @ ({:.0},{:.0})，屏幕 {:.0}×{:.0}（缩放 {:.2}）",
            width, height, x, y, screen.width, screen.height, scale
        ),
    );
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {    #[cfg(target_os = "windows")]
    attach_webview2_debug_port();
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_mock_location::init())
        .plugin(platform::init())
        .plugin(sign_notify::init())
        .plugin(study_overlay::init())
        .plugin(permissions::init())
        .plugin(external_link::init())
        .plugin(secret::init())
        .plugin(attest::init())
        .plugin(integrity::init())
        .plugin(update::init())
        .plugin(android_files::init())
        .plugin(xiaoyuan_android::init());
    // 桌面端的系统通知由官方通知插件承担；安卓端仍走 Kotlin SignNotifyPlugin
    #[cfg(not(target_os = "android"))]
    let builder = builder.plugin(tauri_plugin_notification::init());
    let app = builder
        .setup(|app| {
            use tauri::Manager;
            // 账号库放在私有数据目录（cache 可能被系统清理，凭证不能丢）
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            // 摄像头替身的底片查找依赖数据目录（安卓没有 APPDATA/LOCALAPPDATA，
            // 底片只能放进应用私有目录的 facecam/ 里），先把它记下来。
            facecam::prepare(app.handle());
            // 诊断日志：安卓写到应用外部目录，release 包也能 adb pull；桌面端留在数据目录
            #[cfg(target_os = "android")]
            diag::init(&app.path().document_dir()?)?;
            #[cfg(not(target_os = "android"))]
            diag::init(&data_dir)?;
            // 日志文件就位之后再装 panic hook：hook 的第一件事就是往这个文件里写
            install_panic_hook();
            // 调试端口在建窗口之前就设好了（见 attach_webview2_debug_port），
            // 这里只是把它记下来——排查「注入没进来」时第一眼看这一行
            #[cfg(target_os = "windows")]
            diag::log(
                "web",
                &format!(
                    "WebView2 附加参数：{}",
                    std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").unwrap_or_default()
                ),
            );
            // 本地凭证加密：先装好 DEK，后面所有 store 读写都依赖它。
            // 失败不中止启动——界面还能打开，账号/AI 在读写凭证时会明确报错；
            // 绝不能悄悄回落明文，那等于这层加密不存在。
            if let Err(e) = secret::install_from_android(app.handle()) {
                diag_codes::emit(diag_codes::Event::SecretUnavailable, Some(&e));
            }
            // 客户端身份：device_id 依赖上面装好的 DEK，必须在其之后初始化。
            // 失败同样不中止启动，只有访问青签服务端的命令会明确报错。
            if let Err(e) = identity::init(app.handle()) {
                diag_codes::emit(diag_codes::Event::IdentityUnavailable, Some(&e));
            }
            // 地址解析凭证落盘目录：必须在 DEK 就绪之后设置，否则加密写入会失败
            api::geo::init(&data_dir);
            // 参数包缓存目录：主进程写入，`:core` 读取
            params::init(&data_dir);
            runtime_policy::init(&data_dir);
            // 桌面 Python 运行时随包分发；缺失时 run_python 会明确报错。
            // 开发模式下 Tauri 可能还没把 resources 复制到 target，退回源码目录，
            // 只影响 debug 构建，发布包仍只认 resource_dir。
            #[cfg(not(target_os = "android"))]
            {
                #[allow(unused_mut)]
                let mut python_root = app.path().resource_dir()?.join("resources").join("python");
                #[cfg(debug_assertions)]
                if !python_root.join("python.exe").is_file() {
                    python_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                        .join("resources")
                        .join("python");
                }
                tools::python_runner::init(python_root, data_dir.join("pyenv"));
                // 智能体网页工具的 B 档通道：借认证页/内置浏览器窗口的登录态抓字节。
                // 必须在任何一次作答之前注入；窗口此刻可能还没建，`alive()` 会按需判。
                platform::install_page_bridge(app.handle());
            }
            let store = store::AccountStore::new(&data_dir);
            let queue_store = queue_store::QueueStore::new(&data_dir);
            app.manage(AppState::new(
                store,
                queue_store,
                ai_store::AiStore::new(&data_dir),
            ));
            // 系统级定位会话：现在只搭退出清理框架，真正开始覆盖后由它收口
            app.manage(system_location::SystemLocationState::default());
            // 签到监控只保留博思（没有推送通道）：教学时段 30s、夜间 90s。
            // 学习通已改为 IM 推送 + 进入课程扫一次 + 手动扫描，不再后台轮询。
            monitor::spawn(app.handle().clone());
            // 安卓端的 core 由 `:core` 进程的 Service 通过 JNI 拉起；桌面端没有第二个
            // 进程，core 与主进程同进程，这里直接启动（队列/扫描逻辑因此两端一致）。
            //
            // 第三个参数是缓存目录：智能体产物与页面原文都写在那里，
            // 用户能在「清理缓存」里把它们当垃圾清掉。
            #[cfg(not(target_os = "android"))]
            core::start(
                &data_dir,
                &data_dir,
                &app.path().app_cache_dir()?,
                &data_dir,
                None,
            )?;
            // 主窗口的尺寸与位置按主显示器可用区重算一遍（见 fit_main_window 的注释）
            #[cfg(desktop)]
            {
                fit_main_window(app.handle());
                // 托盘常驻：显示/收入/停止/退出都在这里
                if let Err(e) = desktop_tray::install(app.handle()) {
                    diag::log("app", &format!("创建托盘失败: {e}"));
                }
                // 答题系统悬浮窗对账线程：任务在跑 ↔ 窗口在
                watch_overlay::install(app.handle());
                // 任务在跑时关窗口 = 用户以为任务崩了。这里拦下关闭并通知前端，
                // 窗口消失只应该发生在任务真正结束之后。
                if let Some(window) = app.get_webview_window("main") {
                    let handle = app.handle().clone();
                    window.on_window_event(move |event| {
                        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                            if desktop_tray::block_close_if_running(&handle) {
                                api.prevent_close();
                            }
                        }
                    });
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            cmd_accounts::list_accounts,
            cmd_courses::get_courses,
            cmd_study::start_video_scan,
            cmd_study::get_video_scan,
            cmd_study::mark_video_done,
            cmd_study::start_study_queue,
            cmd_study::get_study_queue,
            cmd_study::stop_study_queue,
            cmd_study::list_study_queues,
            cmd_study::study_overlay_status,
            cmd_study::open_study_overlay_settings,
            cmd_study::stop_study_overlay,
            interview::interview_status,
            interview::interview_start,
            interview::interview_hide,
            interview::interview_stop,
            interview::interview_overlay_push,
            interview::interview_overlay_clear,
            interview::interview_overlay_content,
            interview::interview_set_capture_guard,
            interview_agent::ia_devices,
            interview_agent::ia_start,
            interview_agent::ia_stop,
            interview_agent::ia_status,
            interview_agent::ia_answers,
            interview_agent::config::ia_config_view,
            interview_agent::config::ia_config_save,
            interview_agent::config::ia_test_model,
            interview_agent::context::ia_context_view,
            interview_agent::context::ia_context_clear,
            interview_agent::context::ia_context_remove,
            interview_agent::context::ia_context_note,
            cmd_work::scan_work_tasks,
            cmd_work::scan_course_works,
            cmd_exam::exam_tasks,
            cmd_exam::exam_task_page,
            cmd_exam::exam_enter,
            cmd_survey::survey_status,
            cmd_survey::start_survey_queue,
            cmd_survey::stop_survey_queue,
            cmd_survey::get_survey_queue,
            cmd_quiz::start_quiz_queue,
            cmd_quiz::stop_quiz_queue,
            cmd_quiz::get_quiz_queue,
            cmd_quiz::preview_quiz,
            cmd_quiz::quiz_status,

            cmd_work::start_work_queue,
            cmd_work::get_work_queue,
            cmd_work::stop_work_queue,
            cmd_work::list_work_queues,
            cmd_work::start_answer_queue,
            cmd_work::get_answer_queue,
            cmd_work::stop_answer_queue,
            cmd_work::list_answer_queues,
            cmd_ai::get_ai_config,
            cmd_ai::save_ai_config,
            cmd_ai::save_ai_thinking_scopes,
            cmd_ai::save_student_profile,
            cmd_ai::check_ai_balance,
            cmd_overlay::get_overlay_activity,
            desktop_tray::hide_to_tray,
            watch_overlay::watch_tasks_running,
            watch_overlay::watch_overlay_close,
            cmd_xiaoyuan::xiaoyuan_parse,
            cmd_xiaoyuan::xiaoyuan_pick_document,
            cmd_xiaoyuan::xiaoyuan_page_image,
            cmd_xiaoyuan::xiaoyuan_preview_image,
            cmd_xiaoyuan::xiaoyuan_convert,
            cmd_xiaoyuan::xiaoyuan_save_pdf,
            cmd_xiaoyuan::xiaoyuan_set_orientation,
            external_link::open_external_link,
            permissions::permission_snapshot,
            permissions::permission_request,
            cmd_sign::collect_face,
            cmd_sign::open_captcha,
            cmd_sign::scan_sign_activities,
            cmd_sign::scan_course,
    cmd_sign::sign_location_direct,
            cmd_accounts::web_login,
            cmd_accounts::open_web_page,
            cmd_accounts::open_browser,
            cmd_accounts::take_pending_browser_platform,
            cmd_accounts::logout_account,
            cmd_accounts::list_rencaiya_accounts,
            cmd_accounts::add_rencaiya_account,
            cmd_accounts::logout_rencaiya_account,
            cmd_rencaiya::get_rencaiya_courses,
            cmd_rencaiya::get_rencaiya_course_detail,
            cmd_rencaiya::get_rencaiya_certifications,
            cmd_rencaiya::get_rencaiya_cert_status_options,
            cmd_rencaiya::get_rencaiya_cert_level_options,
            cmd_rencaiya::get_rencaiya_cert_catalog,
            cmd_rencaiya::open_rencaiya_cert_page,
            cmd_rencaiya::get_rencaiya_sign_code,
            cmd_rencaiya::sign_rencaiya_roll_call,
            cmd_rencaiya::get_rencaiya_homeworks,
            cmd_rencaiya::scan_rencaiya_pending_homeworks,
            cmd_rencaiya::start_rencaiya_homework_queue,
            cmd_rencaiya::get_rencaiya_homework_queue,
            cmd_rencaiya::list_rencaiya_homework_queues,
            cmd_rencaiya::stop_rencaiya_homework_queue,
            rencaiya_study::scan_rencaiya_study_courses,
            rencaiya_study::get_rencaiya_study_detail,
            rencaiya_study::start_rencaiya_study_queue,
            rencaiya_study::get_rencaiya_study_queue,
            rencaiya_study::list_rencaiya_study_queues,
            rencaiya_study::stop_rencaiya_study_queue,
            cmd_rencaiya::fill_cert_page,
            cmd_location::start_location_sync,
            cmd_location::start_manual_location_sync,
            cmd_location::reverse_geocode,
            cmd_location::locate_self,
            cmd_location::to_gcj02,
            cmd_location::stop_location_sync,
            cmd_location::mock_location_status,
            cmd_location::start_campus_run,
            cmd_location::pause_campus_run,
            cmd_location::resume_campus_run,
            cmd_location::campus_run_status,
            system_location::system_location_probe,
            system_location::system_location_elevate_probe,
            cmd_sign::list_sign_notices,
            cmd_sign::list_account_issues,
            cmd_sign::take_pending_sign_notice,
            cmd_tools::tool_markdown_to_docx,
            cmd_tools::tool_save_png,
            cmd_tools::task_cache_usage,
            cmd_tools::clear_task_cache,
            cmd_pypkg::python_env,
            cmd_pypkg::install_python_packages,
            cmd_pypkg::uninstall_python_package,
            cmd_pypkg::run_python_env_command,
            user_auth::user_login,
            user_auth::user_register,
            user_auth::user_send_code,
            user_auth::user_send_reset_code,
            user_auth::user_reset_password,
            user_auth::user_status,
            user_auth::user_logout,
            user_auth::list_feature_entitlements,
            update::check_update,
            update::install_update,
            update::update_progress,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    // 正常退出（含关闭主窗口）时清理自己拥有的系统级定位会话。
    // 崩溃/强杀不会走到这里；等真正接入 SetOverridePosition 时，
    // 必须再加独立清理进程，不能只依赖这个钩子。
    app.run(|app_handle, event| {
        if matches!(event, tauri::RunEvent::Exit) {
            use tauri::Manager;
            if let Some(state) = app_handle.try_state::<system_location::SystemLocationState>() {
                state.shutdown();
            }
        }
    });
}
