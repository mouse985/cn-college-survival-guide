#![cfg_attr(debug_assertions, allow(dead_code, unused_variables, unused_mut, unused_imports))]

pub mod agent;
/// 下一代做题智能体（并行开发，未接入业务；验收后替换 `agent`）
pub mod agent_next;
pub mod context;
pub mod context_adapters;
pub mod knowledge;
/// 主控智能体（开发中，未接入业务；设计见 `docs/主控智能体-设计.md`）
pub mod control;
/// 智能体工具的执行宿主：Android 上跑在 `:agent` 一次性进程里
#[cfg(target_os = "android")]
mod agent_host;
// [qingqian] terminal 地基（codex 执行栈 + 沙箱，仅桌面；安卓不带终端）。
#[cfg(not(target_os = "android"))]
pub mod terminal;
pub mod toolkit;
pub mod web_hands;
// codex 复制文件内部用 `crate::exec::`/`crate::spawn::` 等跨模块路径，
// 在 crate 根重导出使这些引用零改动。
#[cfg(not(target_os = "android"))]
pub use terminal::{exec, sandboxing, shell, shell_detect, spawn, support, unified_exec};
mod ad_guard;
mod ai_presets;
mod ai_probe;
mod ai_responses;
mod ai_store;
mod ai_wire;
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
mod cmd_terminal;
mod cmd_tools;
mod cmd_work;
// mod cmd_xiaoyuan;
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
// 禁网工具：对指定 exe 加 Windows 防火墙 block 规则（仅影响该程序，支持热开关）
// mod netblock;
/// 通用站点探针（第一期只读）：能力快照 + 题块反推
pub mod site_generic;
/// 统一页面识别：没有站点规则，只有 DOM 结构
pub mod site_detect;
mod permissions;
mod params;
/// 数据目录总表：所有落盘路径只从这里取，禁止各模块自己拼
mod paths;
mod platform;
#[cfg(windows)]
mod webview_identity;
mod queue;
mod queue_store;
/// 科研助手（第三大智能体）：文献检索·引文·筛选·本地 RAG，与答题/面试助手完全隔离
pub mod research;
mod rencaiya_study;
mod rencaiya_study_core;
mod quiz_queue;
/// 安卓文件桥：系统文件选择器与保存到公共下载目录（Kotlin FileBridgePlugin）；
/// 桌面端为空实现
mod android_files;
// 安卓校园手写稿数据目录：APK assets 里的数据包首次解压到私有目录；桌面端为空实现
// mod xiaoyuan_android;
/// 宿主判定（桌面 / 安卓）：只回答「这是哪类设备」，不承载执行逻辑
mod host;
mod runtime_policy;
mod secret;
mod session;
mod sign_notify;
mod state;
mod store;
mod study_overlay;
// 系统级定位能力探测、UAC 提权通道与退出清理框架
// pub mod system_location;
// 仅禁网工具和桌面系统定位使用。
// #[cfg(windows)]
// mod windows_privilege;
mod survey_queue;
mod tasks_gc;
/// 工具基建（python_runner / markdown_to_docx / code_shot / 校验）：智能体工具面与
/// 终端探针共用，路径助手（python_exe/env_dir）属于平台事实，对外可达
pub mod tools;
mod txvip;
/// 平台级浏览器控制层：智能体直接接管内置浏览器（元素快照/点击/输入/读取/等待），
/// 复用 data-qq-ref 识别机制，供所有智能体组装自己的浏览器工具
mod webctl;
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

/// 给 WebView2 打开调试端口（常驻能力：人脸替身注入与外部 AI 接管都靠它）
///
/// 放在 `run()` 最前面、任何窗口创建之前——WebView2 的附加参数是在
/// 浏览器进程启动时读环境的，窗口建好之后再设就只对下一次启动生效。
/// 用环境变量而不是 `additional_browser_args`：后者会顶掉 Tauri 的默认参数
/// （`--autoplay-policy=no-user-gesture-required` 等），认证弹窗里的
/// `<video>` 就自动播不起来，取流那一步会卡住。
/// WebView2 调试端口分配表写进诊断日志（排查「外部 CDP 看不到标签」用）。
#[cfg(target_os = "windows")]
fn log_webview_debug_ports() {
    crate::diag::log(
        "web",
        &format!(
            "WebView2 调试端口分配：标签环境={}（外部 AI 入口） 专用身份/账号窗口=DevToolsActivePort(动态) 默认环境=不开放",
            crate::platform::REMOTE_DEBUG_PORT,
        ),
    );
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
pub fn run() {
    // 浏览器守护模式（--browser-daemon）：无界面进程，只常驻 CDP 与标签
    // 管理服务，供外部 AI 在青签完全没启动时冷启动接管。不跑任务队列、
    // 不建托盘与悬浮窗，浏览器窗口隐藏。
    let browser_daemon = std::env::args().any(|a| a == "--browser-daemon");
    // 系统浏览器入口：安装器把青签注册进了 Windows 浏览器列表（与 Edge/360
    // 同级），其他应用点链接时以 `qingqian.exe <url>` 拉起。已有实例在跑
    // （标签管理端口可达）就把 URL 转给它开标签，本进程直接退出，避免叠出
    // 第二个完整实例；没有实例才继续正常启动。
    #[cfg(target_os = "windows")]
    if !browser_daemon {
        if let Some(url) = url_arg() {
            if forward_url_to_running_browser(&url) {
                return;
            }
        }
    }
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_mock_location::init())
        .plugin(platform::init())
        .plugin(sign_notify::init())
        .plugin(study_overlay::init())
        .plugin(permissions::init())
        .plugin(ad_guard::init())
        .plugin(external_link::init())
        .plugin(secret::init())
        .plugin(attest::init())
        .plugin(integrity::init())
        .plugin(update::init())
        .plugin(android_files::init());
    // let builder = builder.plugin(xiaoyuan_android::init());
    // 桌面端的系统通知由官方通知插件承担；安卓端仍走 Kotlin SignNotifyPlugin
    #[cfg(not(target_os = "android"))]
    let builder = builder.plugin(tauri_plugin_notification::init());
    let app = builder
        .setup(move |app| {
            use tauri::Manager;
            // 账号库放在私有数据目录（cache 可能被系统清理，凭证不能丢）
            let data_dir = app.path().app_data_dir()?;
            let cache_dir = app.path().app_cache_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            // 本地凭证加密：先装好 DEK，后面所有 store 读写都依赖它。
            // 失败不中止启动——界面还能打开，账号/AI 在读写凭证时会明确报错；
            // 绝不能悄悄回落明文，那等于这层加密不存在。
            if let Err(e) = secret::install_from_android(app.handle()) {
                diag_codes::emit(diag_codes::Event::SecretUnavailable, Some(&e));
            }
            // 数据目录必须在 DEK 之后就位：首次启动要清掉旧布局的文件。
            // 失败直接中止——新旧目录混用会同时写出两份账号数据。
            paths::init(&data_dir, &cache_dir)?;
            // 摄像头替身的底片查找依赖数据目录（安卓没有 APPDATA/LOCALAPPDATA，
            // 底片只能放进应用私有目录的 shared/facecam/ 里），先把它记下来。
            facecam::prepare(app.handle());
            // 诊断日志：安卓写到应用外部目录，release 包也能 adb pull；
            // 桌面端放 logs/，与抓包记录同级
            #[cfg(target_os = "android")]
            diag::init(&app.path().document_dir()?)?;
            #[cfg(not(target_os = "android"))]
            diag::init(&paths::logs()?)?;
            // 日志文件就位之后再装 panic hook：hook 的第一件事就是往这个文件里写
            install_panic_hook();
            // 调试端口改为各创建点显式声明（见 platform::REMOTE_DEBUG_PORT 注释），
            // 这里只把分配表记进日志——排查「外部 CDP 看不到标签」时第一眼看这行
            #[cfg(target_os = "windows")]
            log_webview_debug_ports();
            // 客户端身份：device_id 依赖上面装好的 DEK，必须在其之后初始化。
            // 失败同样不中止启动，只有访问青签服务端的命令会明确报错。
            if let Err(e) = identity::init(app.handle()) {
                diag_codes::emit(diag_codes::Event::IdentityUnavailable, Some(&e));
            }
            // 地址解析凭证落盘目录：必须在 DEK 就绪之后设置，否则加密写入会失败
            api::geo::init(&paths::shared()?);
            // 参数包缓存目录：主进程写入，`:core` 读取。它与账号无关，放共享区
            params::init(&paths::shared()?);
            runtime_policy::init(&paths::shared()?);
            // 桌面 Python 运行时随包分发；路径助手（python_exe/env_dir）供工具层使用。
            // 开发模式下 Tauri 可能还没把 resources 复制到 target，退回源码目录，
            // 只影响 debug 构建，发布包仍只认 resource_dir。
            // 守护模式没有智能体任务，Python 运行时与页面桥都不需要。
            #[cfg(not(target_os = "android"))]
            if !browser_daemon {
                #[allow(unused_mut)]
                let mut python_root = app.path().resource_dir()?.join("resources").join("python");
                #[cfg(debug_assertions)]
                if !python_root.join("python.exe").is_file() {
                    python_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                        .join("resources")
                        .join("python");
                }
                tools::python_runner::init(python_root, paths::pyenv()?);
                // 智能体网页工具的 B 档通道：借认证页/内置浏览器窗口的登录态抓字节。
                // 必须在任何一次作答之前注入；窗口此刻可能还没建，`alive()` 会按需判。
                platform::install_page_bridge(app.handle());
            }
            let store = store::AccountStore::new();
            let queue_store = queue_store::QueueStore::new();
            app.manage(AppState::new(
                store,
                queue_store,
                ai_store::AiStore::new(),
            ));
            // 科研助手（第三大智能体）：独立的配置存储与运行态，与答题/面试助手互不交叉
            app.manage(research::config::ResearchStore::new());
            app.manage(research::Runtime::new());
            // 系统级定位会话：现在只搭退出清理框架，真正开始覆盖后由它收口
            // app.manage(system_location::SystemLocationState::default());
            // 签到监控只保留博思（没有推送通道）：教学时段 30s、夜间 90s。
            // 学习通已改为 IM 推送 + 进入课程扫一次 + 手动扫描，不再后台轮询。
            // 守护模式不跑任何任务队列，监控与 core 都不启动。
            if !browser_daemon {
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
                    &cache_dir,
                    &paths::logs()?,
                    None,
                )?;
            }
            // 主窗口的尺寸与位置按主显示器可用区重算一遍（见 fit_main_window 的注释）
            #[cfg(desktop)]
            {
                if browser_daemon {
                    // 守护模式：主窗口隐藏而不是销毁——窗口数保持 ≥1，
                    // 「最后一个窗口关闭」的退出条件永远不触发（实测在 setup
                    // 里 destroy 主窗口会绕过 ExitRequested 直接退出进程）。
                    // 前端照常加载但不显示，只有标签管理服务按需拉起的隐藏浏览器窗口。
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.hide();
                    }
                }
                // 浏览器控制服务常驻：CDP 调试端口（9223，标签环境显式声明）+ 标签
                // 管理端口（9224，browser.rs）。应用一启动就绪，外部 AI 无需任何
                // 人工铺垫即可接管；守护模式下这是进程唯一的存在意义，普通模式
                // 则随应用常驻。
                if let Err(e) = browser::ensure_ui_server(app.handle().clone()) {
                    diag::log("app", &format!("浏览器控制服务启动失败: {e}"));
                }
                // 科研助手开放接口（第三方 AI/软件接入层）：127.0.0.1 + Bearer 令牌，
                // 端点与设置页状态卡见 research::open_api。启动失败只记日志不拦应用。
                if let Err(e) = research::open_api::ensure_server(app.handle().clone()) {
                    diag::log("research", &format!("科研开放接口启动失败: {e}"));
                }
                // 默认浏览器入口：走到这里说明 run() 顶部的转发没找到已运行实例，
                // 把链接开进自己的内置浏览器（守护模式下窗口隐藏）。
                if let Some(url) = url_arg() {
                    if let Err(e) = browser::open(app.handle(), &url) {
                        diag::log("app", &format!("浏览器打开链接失败: {e}"));
                    }
                }
                if !browser_daemon {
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
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            cmd_accounts::list_accounts,
            cmd_terminal::terminal_run,
            cmd_terminal::terminal_open,
            cmd_terminal::terminal_write,
            cmd_terminal::terminal_read,
            cmd_terminal::terminal_resize,
            cmd_terminal::terminal_close,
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
            context_adapters::interview::ia_context_view,
            context_adapters::interview::ia_context_clear,
            context_adapters::interview::ia_context_remove,
            context_adapters::interview::ia_context_note,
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
            cmd_ai::model_presets,
            cmd_ai::probe_model_caps,
            cmd_ai::add_ai_model,
            cmd_ai::set_ai_model_key,
            cmd_ai::recheck_ai_model,
            cmd_ai::remove_ai_model,
            cmd_ai::assign_ai_model,
            cmd_ai::save_shared_llm,
            cmd_ai::save_ai_thinking_scopes,
            cmd_ai::save_ai_tool_toggles,
            cmd_ai::toolkit_catalog,
            cmd_ai::save_student_profile,
            cmd_ai::check_ai_balance,
            cmd_overlay::get_overlay_activity,
            cmd_overlay::get_web_answer_task,
            cmd_overlay::stop_web_answer,
            cmd_survey::list_survey_queues,
            cmd_quiz::list_quiz_queues,
            desktop_tray::hide_to_tray,
            watch_overlay::watch_tasks_running,
            watch_overlay::watch_overlay_close,
            /* 停用，保留原实现。
            cmd_xiaoyuan::xiaoyuan_parse,
            cmd_xiaoyuan::xiaoyuan_pick_document,
            cmd_xiaoyuan::xiaoyuan_page_image,
            cmd_xiaoyuan::xiaoyuan_preview_image,
            cmd_xiaoyuan::xiaoyuan_convert,
            cmd_xiaoyuan::xiaoyuan_save_pdf,
            cmd_xiaoyuan::xiaoyuan_set_orientation,
            */
            external_link::open_external_link,
            permissions::permission_snapshot,
            permissions::permission_request,
            ad_guard::adguard_snapshot,
            ad_guard::adguard_set_enabled,
            ad_guard::adguard_request,
            ad_guard::adguard_clear_stats,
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
            /* 停用，保留原实现。
            system_location::system_location_probe,
            system_location::system_location_elevate_probe,
            */
            /* 禁网工具停用，保留原命令列表。
            netblock::netblock_status,
            netblock::netblock_pick_exe,
            netblock::netblock_list_processes,
            netblock::netblock_list_installed,
            netblock::netblock_rules,
            netblock::netblock_add,
            netblock::netblock_toggle,
            netblock::netblock_remove,
            netblock::netblock_relaunch_elevated,
            */
            cmd_sign::list_sign_notices,
            cmd_sign::list_account_issues,
            cmd_sign::take_pending_sign_notice,
            cmd_tools::tool_markdown_to_docx,
            cmd_tools::tool_save_png,
            cmd_tools::task_cache_usage,
            cmd_tools::clear_task_cache,
            cmd_pypkg::python_env,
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
            // 知识库（SQLite + sqlite-vec + FTS5）
            knowledge::knowledge_status,
            knowledge::knowledge_documents,
            knowledge::knowledge_doc_chunks,
            knowledge::knowledge_import,
            knowledge::knowledge_auto_sync,
            knowledge::knowledge_sync,
            knowledge::knowledge_reindex,
            knowledge::knowledge_auto_index,
            knowledge::knowledge_search,
            knowledge::knowledge_graph,
            context::insights::context_insights_overview,
            context::insights::context_insights_session,
            context::insights::context_insights_timeline,
            context::insights::context_insights_browser,
            context::insights::context_insights_step_detail,
            context::insights::context_insights_events,
            context::insights::context_insights_file_activity,
            context::insights::context_insights_commands,
            // 科研助手（第三大智能体，命令独立命名空间）：对话 + 会话管理 + 模块热安装
            research::cmd::research_get_config,
            research::cmd::research_save_sources,
            diag::client_diag,
            research::cmd::research_chat,
            research::cmd::research_attach,
            research::cmd::research_stop,
            research::cmd::research_list_sessions,
            research::cmd::research_get_session,
            research::cmd::research_get_pool,
            research::cmd::research_get_keys,
            research::cmd::research_rename_session,
            research::cmd::research_pin_session,
            research::cmd::research_delete_session,
            research::cmd::research_mod_status,
            research::cmd::research_mod_install,
            research::cmd::research_mod_remove,
            research::cmd::research_mod_stop,
            research::cmd::research_mod_logs,
            research::cmd::research_open_api_status,
            // 工作台：工程文件夹文件操作 + 内嵌浏览器（必须在 invoke_handler 里注册，
            // 否则前端调用报 "Command research_list_dir not found"）
            research::cmd::research_list_dir,
            research::cmd::research_upload_file,
            research::cmd::research_read_data_url,
            research::cmd::research_read_sheet,
            research::cmd::research_read_doc_text,
            research::cmd::research_read_file,
            research::cmd::research_write_file,
            research::cmd::research_rename_file,
            research::cmd::research_delete_file,
            research::cmd::research_reveal,
            research::cmd::research_web_attach,
            research::cmd::research_web_bounds,
            research::cmd::research_web_hide,
            research::cmd::research_web_detach,
            research::cmd::research_web_navigate,
            research::cmd::research_web_back,
            research::cmd::research_web_forward,
            research::cmd::research_web_reload,
            research::cmd::research_web_capture_toggle,
            research::cmd::research_web_capture_open,
            research::cmd::research_web_capture_status,
            // 项目沙箱：审批模式查询/切换 + 审批回填
            research::cmd::research_permission_get,
            research::cmd::research_permission_set,
            research::cmd::research_approve,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(move |_app_handle, event| {
        match &event {
            /* 停用，保留原实现。
            // 正常退出（含关闭主窗口）时清理自己拥有的系统级定位会话。
            // 崩溃/强杀不会走到这里；等真正接入 SetOverridePosition 时，
            // 必须再加独立清理进程，不能只依赖这个钩子。
            tauri::RunEvent::Exit => {
                use tauri::Manager;
                if let Some(state) = _app_handle.try_state::<system_location::SystemLocationState>() {
                    state.shutdown();
                }
            }
            */
            // 守护模式：最后一个窗口关了也继续活着——CDP 与标签管理服务保持
            // 在线等 AI 下一次冷启动使用；停止走 /api/shutdown 或结束进程。
            tauri::RunEvent::ExitRequested { code, api, .. } if browser_daemon && code.is_none() => {
                api.prevent_exit();
            }
            _ => {}
        }
    });
}

/// 命令行里的首个 http(s) URL（安装器把青签注册成系统浏览器后，
/// 其他应用点链接会以 `qingqian.exe <url>` 拉起本进程）
#[cfg(target_os = "windows")]
fn url_arg() -> Option<String> {
    std::env::args()
        .skip(1)
        .find(|a| a.starts_with("http://") || a.starts_with("https://"))
}

/// 已有实例在跑就把 URL 转给它开标签：连标签管理端口（9224，或
/// browser_port.txt 里记录的实际端口）发 /api/new。发出即视为送达——
/// 端口能连通就说明实例在跑，本进程必须退出而不是再起一个完整实例。
#[cfg(target_os = "windows")]
fn forward_url_to_running_browser(url: &str) -> bool {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;

    let mut ports = vec![browser::AI_PORT];
    if let Ok(path) = paths::shared().map(|dir| dir.join("browser_port.txt")) {
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(port) = text.trim().parse::<u16>() {
                if port != browser::AI_PORT {
                    ports.push(port);
                }
            }
        }
    }
    for port in ports {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_secs(1)) else {
            continue;
        };
        let req = format!(
            "GET /api/new?u={} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
            urlencoding::encode(url)
        );
        if s.write_all(req.as_bytes()).is_err() {
            continue;
        }
        let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
        let mut buf = String::new();
        // 只认青签自己的应答形状（{"ok":...}），避免端口被其他 HTTP 服务
        // 恰好占用时误判「实例在跑」而悄悄退出
        if s.read_to_string(&mut buf).is_ok() && buf.contains("HTTP/1.") && buf.contains("\"ok\"") {
            return true;
        }
    }
    false
}
