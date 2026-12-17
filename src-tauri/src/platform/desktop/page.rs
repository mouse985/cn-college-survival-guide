//! 页内写回原语：脚本执行、弹幕/呼吸灯、页面识别、填答、上传与抓字节。
//!
//! 这里只负责「把一段脚本交给 page_eval 并解释结果」，场景协议留在
//! cmd_rencaiya 等输入口。

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};

use crate::error::{AppError, Result};

use super::nav::normalize_target;
use super::scripts::{CERT_REPORT_JS, MARK_PROBE_JS, PAGE_ATTACH_URL_JS, PAGE_FETCH_JS};

/// 多标签浏览器的内容 webview 是运行时动态创建的，这里单独登记，
/// 通用答题轮询才能看到标签页。
static EXTRA_TABS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

fn extra_tabs() -> &'static Mutex<Vec<String>> {
    EXTRA_TABS.get_or_init(|| Mutex::new(Vec::new()))
}

/// 标签页启动脚本：与内置浏览窗口同一套（不装防失焦守卫）。
pub(crate) fn boot_script() -> String {
    format!(
        "window.__qqNoGuard = true;\n{}",
        super::scripts::INJECT_BOOT_JS
    )
}

/// 认证/考试标签的启动脚本：保留防失焦守卫。
///
/// 认证与考试页会检查页面失焦（切窗口/切标签的 anti-cheat），旧的独立认证窗口
/// 就是带守卫运行的；普通标签才跳过这层。
pub(crate) fn cert_boot_script() -> String {
    super::scripts::INJECT_BOOT_JS.to_string()
}

/// 登记一个标签 webview，并确保轮询线程在跑。
pub(crate) fn watch_extra_tab(app: &AppHandle, label: &str) {
    {
        let mut list = extra_tabs().lock().unwrap_or_else(|e| e.into_inner());
        if !list.iter().any(|item| item == label) {
            list.push(label.to_string());
        }
    }
    watch_page_marks(app.clone());
}

/// 当前还活着的标签 webview label 列表。
pub(super) fn live_tabs(app: &AppHandle) -> Vec<String> {
    let mut list = extra_tabs().lock().unwrap_or_else(|e| e.into_inner());
    // 标签关闭后 webview 会被销毁，顺手把死标签剔掉，列表不会随着开开关关一直涨
    list.retain(|label| app.get_webview(label).is_some());
    list.clone()
}

struct DesktopPageBridge {
    app: AppHandle,
}

impl crate::agent::web::PageBridge for DesktopPageBridge {
    fn alive(&self) -> bool {
        !live_tabs(&self.app).is_empty()
    }

    fn fetch_bytes(&self, url: &str) -> crate::error::Result<Vec<u8>> {
        let label = live_tabs(&self.app)
            .into_iter()
            .next()
            .ok_or_else(|| {
                crate::error::AppError::Api("没有可用的网页窗口，页内抓取已跳过".to_string())
            })?;
        page_fetch_bytes(&self.app, &label, url)
    }
}

pub fn install_page_bridge(app: &AppHandle) {
    crate::agent::web::install_page_bridge(Box::new(DesktopPageBridge { app: app.clone() }));
}

pub(super) static PAGE_GUARD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static PROBE_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn set_page_guard(app: &AppHandle, label: &str, on: bool) {
    PAGE_GUARD.store(on, std::sync::atomic::Ordering::SeqCst);
    let _ = page_glow(app, label, on);
}

struct PageGuardOff {
    app: AppHandle,
    label: String,
    active: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl Drop for PageGuardOff {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.active.lock() {
            if guard.as_deref() == Some(self.label.as_str()) {
                *guard = None;
            }
        }
        set_page_guard(&self.app, &self.label, false);
    }
}

pub(super) fn watch_page_marks(app: AppHandle) {
    use std::sync::atomic::{AtomicBool, Ordering};

    static RUNNING: AtomicBool = AtomicBool::new(false);
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }

    std::thread::spawn(move || {
        let busy = std::sync::Arc::new(AtomicBool::new(false));
        let active: std::sync::Arc<std::sync::Mutex<Option<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        let mut last_url: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        let mut injected: std::collections::HashMap<String, bool> =
            std::collections::HashMap::new();
        let mut stale_logged: std::collections::HashMap<String, bool> =
            std::collections::HashMap::new();
        loop {
            std::thread::sleep(Duration::from_millis(800));
            // 多标签浏览器的全部标签页，在同一轮里一起探测
            let alive = live_tabs(&app);
            if alive.is_empty() {
                RUNNING.store(false, Ordering::SeqCst);
                break;
            }

            for label in alive {
                let raw = match page_eval(&app, &label, MARK_PROBE_JS) {
                    Ok(value) => value,
                    Err(_) => continue,
                };
                let probe: serde_json::Value =
                    serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);

                let url = probe.get(3).and_then(|v| v.as_str()).unwrap_or("");
                if !url.is_empty() && url != "about:blank" {
                    let changed = last_url.get(&label).map(|old| old != url).unwrap_or(true);
                    if changed {
                        crate::diag::log("web", &format!("[{label}] 页面={url}"));
                        last_url.insert(label.clone(), url.to_string());
                    }
                    let ok = probe.get(4).and_then(|v| v.as_bool()).unwrap_or(false);
                    let was = injected.insert(label.clone(), ok);
                    if !ok && was != Some(false) {
                        crate::diag::log(
                            "web",
                            &format!("[{label}] 启动脚本没有注入这个文档，地址栏与页内触发点都不会出现"),
                        );
                    }
                }

                apply_window_size(&app, &label, probe.get(1).and_then(|v| v.as_str()).unwrap_or(""));
                if let Some(cmd) = probe.get(2).and_then(|v| v.as_str()) {
                    if !cmd.is_empty() {
                        run_page_command(&app, &label, cmd);
                    }
                }

                if probe.get(5).and_then(|v| v.as_bool()).unwrap_or(false) {
                    dump_dom(&app, &label);
                }

                if probe.get(6).and_then(|v| v.as_bool()).unwrap_or(false)
                    && !PROBE_BUSY.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    let probe_app = app.clone();
                    let probe_label = label.clone();
                    tauri::async_runtime::spawn(async move {
                        let lines = match page_detect_lines(&probe_app, &probe_label) {
                            Ok(lines) => lines,
                            Err(e) => vec![format!("通用探针失败：{e}")],
                        };
                        let _ = page_show_report(&probe_app, &probe_label, &lines);
                        PROBE_BUSY.store(false, std::sync::atomic::Ordering::SeqCst);
                    });
                }

                let lit = probe.get(7).and_then(|v| v.as_bool()).unwrap_or(false);
                let mine = active
                    .lock()
                    .map(|guard| guard.as_deref() == Some(label.as_str()))
                    .unwrap_or(false);
                if lit && !mine {
                    let _ = page_glow(&app, &label, false);
                    if !stale_logged.get(&label).copied().unwrap_or(false) {
                        stale_logged.insert(label.clone(), true);
                        crate::diag::log(
                            "web",
                            &format!("[{label}] 已经没人在答，灯还亮着，强制关灯"),
                        );
                    }
                } else if !lit && stale_logged.get(&label).copied().unwrap_or(false) {
                    stale_logged.insert(label.clone(), false);
                }

                if !probe
                    .get(0)
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                {
                    continue;
                }
                if busy.swap(true, Ordering::SeqCst) {
                    let _ = page_eval(&app, &label, "window.__qqFillReq = false");
                    crate::diag::log("web", &format!("[{label}] 答题进行中，忽略再次触发"));
                    continue;
                }
                let _ = page_eval(&app, &label, "window.__qqFillReq = false");
                crate::diag::log("web", &format!("[{label}] 读到达成标记，开始答题"));

                let app2 = app.clone();
                let busy2 = busy.clone();
                let active2 = active.clone();
                let label2 = label.clone();
                if let Ok(mut guard) = active.lock() {
                    *guard = Some(label.clone());
                }
                set_page_guard(&app, &label, true);
                tauri::async_runtime::spawn(async move {
                    let off = PageGuardOff {
                        app: app2.clone(),
                        label: label2.clone(),
                        active: active2,
                    };
                    let _ = crate::cmd_rencaiya::fill_from_page(&app2, &label2).await;
                    drop(off);
                    busy2.store(false, Ordering::SeqCst);
                });
            }
        }
    });
}

fn apply_window_size(app: &AppHandle, label: &str, size: &str) {
    let (width, height) = match size {
        "wide" => (1280.0, 900.0),
        "narrow" => (430.0, 860.0),
        _ => return,
    };
    if let Some(window) = app.get_webview_window(label) {
        let _ = window.set_size(tauri::LogicalSize::new(width, height));
    }
}

fn dump_dom(app: &AppHandle, label: &str) {
    let message = match dump_dom_file(app, label) {
        Ok(message) => message,
        Err(message) => message,
    };
    crate::diag::log("web", &format!("[{label}] {message}"));
    let _ = page_show_report(app, label, &[message]);
}

fn dump_dom_file(app: &AppHandle, label: &str) -> std::result::Result<String, String> {
    let path = dump_dom_path(app, label)?;
    let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    Ok(format!("已导出 {bytes} 字节 DOM\n{}", path.display()))
}

pub fn dump_dom_path(
    app: &AppHandle,
    label: &str,
) -> std::result::Result<std::path::PathBuf, String> {
    let raw = page_eval(app, label, "document.documentElement.outerHTML")
        .map_err(|e| format!("导出 DOM 失败：{e}"))?;
    let html: String = serde_json::from_str(&raw).unwrap_or(raw);
    let dir = crate::paths::logs()
        .map_err(|e| format!("找不到日志目录：{e}"))?
        .join("web_dom");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建 web_dom 目录失败：{e}"))?;
    let path = dir.join(format!("{label}-{}.html", crate::store::now_unix()));
    std::fs::write(&path, html.as_bytes()).map_err(|e| format!("写 DOM 失败：{e}"))?;
    Ok(path)
}

fn run_page_command(app: &AppHandle, label: &str, cmd: &str) {
    if cmd == "close" {
        if let Some(window) = app.get_webview_window(label) {
            let _ = window.close();
        }
        return;
    }
    if PAGE_GUARD.load(std::sync::atomic::Ordering::SeqCst) {
        crate::diag::log("web", &format!("[{label}] 答题中，忽略页面命令：{cmd}"));
        return;
    }
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    if let Some(target) = cmd.strip_prefix("nav:") {
        match normalize_target(target) {
            Ok(url) => {
                crate::diag::log("web", &format!("[{label}] 导航到 {url}"));
                if let Err(e) = window.navigate(url) {
                    crate::diag::log("web", &format!("[{label}] 导航失败：{e}"));
                }
            }
            Err(e) => crate::diag::log("web", &format!("[{label}] 地址无效：{e}")),
        }
        return;
    }
    let js = match cmd {
        "back" => "history.back()",
        "forward" => "history.forward()",
        "reload" => "location.reload()",
        other => {
            crate::diag::log("web", &format!("[{label}] 未知命令：{other}"));
            return;
        }
    };
    let _ = window.eval(js);
}

pub fn page_eval(app: &AppHandle, label: &str, js: &str) -> Result<String> {
    let t0 = crate::diag::now_ms();
    let out = eval_page_script(app, label, js);
    let cost = crate::diag::now_ms() - t0;
    if cost >= 100 {
        crate::diag::log("web", &format!("[页面脚本慢] {label} {}B {cost}ms", js.len()));
    }
    out
}

fn eval_page_script(app: &AppHandle, label: &str, js: &str) -> Result<String> {
    use webview2_com::ExecuteScriptCompletedHandler;

    let webview = app
        .get_webview(label)
        .ok_or_else(|| AppError::Platform("网页窗口未打开".into()))?;

    let (result_tx, result_rx) = std::sync::mpsc::channel::<std::result::Result<String, String>>();
    let (start_tx, start_rx) = std::sync::mpsc::channel::<std::result::Result<(), String>>();
    let script = js.to_string();

    webview
        .with_webview(move |wv| {
            let started = (|| -> std::result::Result<(), String> {
                let core = unsafe { wv.controller().CoreWebView2() }.map_err(|e| e.to_string())?;
                let sender = result_tx.clone();
                let handler = ExecuteScriptCompletedHandler::create(Box::new(
                    move |hr: windows::core::Result<()>, json: String| {
                        let out = match hr {
                            Ok(()) => Ok(json),
                            Err(e) => Err(format!("页面脚本执行失败：{e}")),
                        };
                        let _ = sender.send(out);
                        Ok(())
                    },
                ));
                let wide = windows::core::HSTRING::from(script);
                unsafe { core.ExecuteScript(&wide, &handler) }.map_err(|e| e.to_string())
            })();
            let _ = start_tx.send(started);
        })
        .map_err(|e| AppError::Platform(format!("网页窗口不可用: {e}")))?;

    start_rx
        .recv()
        .map_err(|_| AppError::Platform("网页脚本没能发起".into()))?
        .map_err(AppError::Platform)?;

    result_rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| AppError::Platform("网页脚本响应超时".into()))?
        .map_err(AppError::Platform)
}

pub fn page_glow(app: &AppHandle, label: &str, on: bool) -> Result<()> {
    let js = format!("try{{window.__qqGlow&&window.__qqGlow({on})}}catch(e){{}}");
    page_eval(app, label, &js).map(|_| ())
}

pub fn page_detect(app: &AppHandle, label: &str) -> Result<crate::site_detect::DetectPage> {
    let url = app
        .get_webview(label)
        .and_then(|window| window.url().ok())
        .map(|url| url.to_string())
        .unwrap_or_default();
    let raw = page_eval(app, label, &crate::site_detect::detect_js())?;
    let page = crate::site_detect::parse(&url, &raw).map_err(AppError::Platform)?;
    crate::diag::log(
        "web",
        &format!(
            "[{label}] 页面识别：{}；指纹={}；{url}",
            page.summary(),
            page.fingerprint
        ),
    );
    Ok(page)
}

/// 主控手眼路由：`frame` 为空 = 主文档（`page_eval`）；非空 = 按完整 URL
/// 匹配框架执行（`frame_eval`，宿主特权跨域）。所有识别/写回原语共用
/// 这一条路由——框架题与主文档题在上层是同一种东西。
fn eval_routed(app: &AppHandle, label: &str, frame: &str, js: &str) -> Result<String> {
    if frame.is_empty() {
        page_eval(app, label, js)
    } else {
        super::frame::frame_eval(app, label, frame, js)
    }
}

/// 识别一个"视图"：`frame` 为空识别主文档，非空识别对应框架。
#[cfg(target_os = "windows")]
pub fn page_detect_in(app: &AppHandle, label: &str, frame: &str) -> Result<crate::site_detect::DetectPage> {
    let url = if frame.is_empty() {
        app.get_webview(label)
            .and_then(|window| window.url().ok())
            .map(|url| url.to_string())
            .unwrap_or_default()
    } else {
        frame.to_string()
    };
    let raw = eval_routed(app, label, frame, &crate::site_detect::detect_js())?;
    let page = crate::site_detect::parse(&url, &raw).map_err(AppError::Platform)?;
    crate::diag::log(
        "web",
        &format!(
            "[{label}] 页面识别：{}；指纹={}；{url}",
            page.summary(),
            page.fingerprint
        ),
    );
    Ok(page)
}

/// 整卷回读用：主文档 + 全部子框架的识别结果合并成一张视图。
/// 框架题（`PageQuestion.frame` 非空）只在这里能被回读看到。
#[cfg(target_os = "windows")]
pub fn page_detect_all(app: &AppHandle, label: &str) -> Result<crate::site_detect::DetectPage> {
    let mut page = page_detect_in(app, label, "")?;
    match super::frame::frame_urls(app, label) {
        Ok(urls) => {
            for url in urls {
                if url == page.url {
                    continue; // 主框架与主文档同址，不重复识别
                }
                if let Ok(fp) = page_detect_in(app, label, &url) {
                    for mut q in fp.questions {
                        q.frame = url.clone();
                        page.questions.push(q);
                    }
                }
            }
            crate::diag::log(
                "web",
                &format!("[{label}] 整卷回读（含框架）：{} 个视图", page.questions.len()),
            );
        }
        Err(e) => crate::diag::log("web", &format!("[{label}] 整卷回读跳过框架：{e}")),
    }
    Ok(page)
}

pub fn page_click_option(
    app: &AppHandle,
    label: &str,
    frame: &str,
    option_ref: &str,
) -> Result<(bool, String)> {
    let raw = eval_routed(app, label, frame, &crate::site_detect::click_js(option_ref))?;
    let json: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| AppError::Platform(format!("点选项结果解析失败：{e}；原文：{raw}")))?;
    if !json.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
        let error = json
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("页面没有给出失败原因");
        return Err(AppError::Platform(format!("点选项失败：{error}")));
    }
    let checked = json
        .get("checked")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let value = json
        .get("value")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    Ok((checked, value))
}

pub fn page_set_fields(
    app: &AppHandle,
    label: &str,
    frame: &str,
    block_ref: &str,
    text: &str,
) -> Result<usize> {
    let raw = eval_routed(app, label, frame, &crate::site_detect::set_fields_js(block_ref, text))?;
    let json: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| AppError::Platform(format!("填答结果解析失败：{e}；原文：{raw}")))?;
    if !json.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
        let error = json
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("页面没有给出失败原因");
        return Err(AppError::Platform(format!("写填空失败：{error}")));
    }
    Ok(json.get("count").and_then(|v| v.as_u64()).unwrap_or(0) as usize)
}

pub fn page_set_prose(
    app: &AppHandle,
    label: &str,
    frame: &str,
    block_ref: &str,
    text: &str,
) -> Result<String> {
    let raw = eval_routed(app, label, frame, &crate::site_detect::set_prose_js(block_ref, text))?;
    let json: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| AppError::Page(format!("正文写入结果解析失败：{e}；原文：{raw}")))?;
    if !json.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
        let error = json
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("页面没有给出失败原因");
        return Err(AppError::Page(format!("写正文失败：{error}")));
    }
    let via = json
        .get("via")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    crate::diag::log(
        "web",
        &format!("[{label}] 正文已写入：通道={via}，{} 字", text.chars().count()),
    );
    Ok(via)
}

pub fn page_set_code(
    app: &AppHandle,
    label: &str,
    frame: &str,
    block_ref: &str,
    code: &str,
) -> Result<String> {
    let raw = eval_routed(app, label, frame, &crate::site_detect::set_code_js(block_ref, code))?;
    let json: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| AppError::Page(format!("代码写入结果解析失败：{e}；原文：{raw}")))?;
    if !json.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
        let error = json
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("页面没有给出失败原因");
        return Err(AppError::Page(format!("写代码失败：{error}")));
    }
    let via = json
        .get("via")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    crate::diag::log(
        "web",
        &format!("[{label}] 代码已写入：通道={via}，{} 字", code.chars().count()),
    );
    Ok(via)
}

/// 附件写回的结果：页面上真落了几个、页面自己点了哪些按钮
#[derive(Debug, Clone, Default)]
pub struct UploadOutcome {
    /// 题块里出现了几个我们传上去的文件名（落地证据）
    pub uploaded: usize,
    /// 落地的文件名
    pub names: Vec<String>,
    /// 状态机点过的按钮文案（上传 / 确认 / 插入），排障用
    pub driver: Vec<String>,
    /// 页面里被点亮出来的 file input 个数
    pub inputs: usize,
}

/// 往页面的上传口里塞附件（通用：只认 `input[type=file]` 与「上传 / 确认」按钮）
///
/// 为什么不用 CDP 的 `DOM.setFileInputFiles`：那条路要 nodeId、要额外的 CDP 通道，
/// 而页面自己的 `input.files = DataTransfer.files` 实测完全可用，且与现有其它
/// 写回原语同构（都是「一段脚本交给 `page_eval`」）。这里只多了一层编排：
/// 分片灌字节 → 启动页内状态机 → 轮询结果。
///
/// 返回 `Ok(None)` = 这题页面上没有可用的上传口，调用方必须如实说明，
/// 不能当成「已提交」。
pub fn page_upload_files(
    app: &AppHandle,
    label: &str,
    block_ref: &str,
    upload_ref: &str,
    files: &[crate::site_detect::EditorFile],
) -> Result<Option<UploadOutcome>> {
    if files.is_empty() || upload_ref.is_empty() || block_ref.is_empty() {
        return Ok(None);
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let total = files.len();
    crate::diag::log(
        "web",
        &format!(
            "[{label}] 附件上传：开始，{total} 个文件（{}），上传口={upload_ref}",
            files
                .iter()
                .map(|f| format!("{} {}KB", f.name, (f.data.len() * 3 / 4) / 1024))
                .collect::<Vec<_>>()
                .join(" / ")
        ),
    );

    let mut acc = UploadAcc::default();
    let mut tokens: Vec<String> = Vec::new();
    let mut failure: Option<AppError> = None;
    for (index, file) in files.iter().enumerate() {
        let token = format!("up-{stamp}-{index}");
        tokens.push(token.clone());
        if let Err(e) = upload_one(app, label, &token, block_ref, upload_ref, index, total, file, &mut acc)
        {
            failure = Some(e);
            break;
        }
    }
    for token in &tokens {
        let _ = page_eval(app, label, &crate::site_detect::upload_cleanup_js(token));
    }
    if let Some(e) = failure {
        return Err(e);
    }
    crate::diag::log(
        "web",
        &format!(
            "[{label}] 附件上传：已落地 {} 个（{}），点亮 {} 个文件框，页面按钮：{}",
            acc.names.len(),
            acc.names.join(" / "),
            acc.inputs,
            if acc.driver.is_empty() {
                "无".to_string()
            } else {
                acc.driver.join(" → ")
            }
        ),
    );
    Ok(Some(UploadOutcome {
        uploaded: acc.names.len(),
        names: acc.names,
        driver: acc.driver,
        inputs: acc.inputs,
    }))
}

/// `page_upload_files` 的累加器：一轮一个文件，逐轮往里加
#[derive(Default)]
struct UploadAcc {
    names: Vec<String>,
    driver: Vec<String>,
    inputs: usize,
}

/// 传一个文件：灌字节 → 起点亮 → 轮询 → 落地
///
/// 一次只塞一个文件是有原因的：多文件一起塞进 `input.files` 时，页面的上传队列
/// 会错乱（实测塞 7 个、页面上报「选中 16 个」，进度停在 2%，点「开始上传」也起不来），
/// 而「这一轮到底有没有落地」也就无从判定。一次一个既符合人手工操作，
/// 又让每一轮都能拿到明确的成败。
#[allow(clippy::too_many_arguments)]
fn upload_one(
    app: &AppHandle,
    label: &str,
    token: &str,
    block_ref: &str,
    upload_ref: &str,
    index: usize,
    total: usize,
    file: &crate::site_detect::EditorFile,
    acc: &mut UploadAcc,
) -> Result<()> {
    // 单片 base64 长度：200000 是 4 的整数倍，不会把 base64 的 4 字节组切开
    const CHUNK: usize = 200_000;
    let up_t0 = Instant::now();
    let mut chunks = 0usize;
    let meta = [(file.name.as_str(), file.mime.as_str())];
    page_eval(
        app,
        label,
        &crate::site_detect::upload_seed_js(token, block_ref, upload_ref, &meta),
    )?;
    let mut at = 0usize;
    while at < file.data.len() {
        let mut cut = (at + CHUNK).min(file.data.len());
        while cut > at && !file.data.is_char_boundary(cut) {
            cut -= 1;
        }
        page_eval(
            app,
            label,
            &crate::site_detect::upload_chunk_js(token, 0, &file.data[at..cut]),
        )?;
        chunks += 1;
        at = cut;
    }
    page_eval(app, label, &crate::site_detect::upload_start_js(token))?;

    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let raw = page_eval(app, label, &crate::site_detect::upload_poll_js(token))?;
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
        if value.get("done").and_then(|v| v.as_bool()).unwrap_or(false) {
            if !value.get("good").and_then(|v| v.as_bool()).unwrap_or(false) {
                let why = value
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("页面没有给出失败原因");
                let trace = value
                    .get("trace")
                    .and_then(|v| v.as_array())
                    .map(|list| {
                        list.iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                            .join(" → ")
                    })
                    .unwrap_or_default();
                return Err(AppError::Page(format!(
                    "第 {}/{} 个附件（{}）没能传上去：{why}（过程：{trace}）",
                    index + 1,
                    total,
                    file.name
                )));
            }
            let names: Vec<String> = value
                .get("hit")
                .and_then(|v| v.as_array())
                .map(|list| {
                    list.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            if names.is_empty() {
                return Err(AppError::Page(format!(
                    "第 {}/{} 个附件（{}）没有落到页面上",
                    index + 1,
                    total,
                    file.name
                )));
            }
            let driver: Vec<String> = value
                .get("driver")
                .and_then(|v| v.as_array())
                .map(|list| {
                    list.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let inputs = value.get("inputs").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            acc.inputs = acc.inputs.max(inputs);
            acc.driver.extend(driver);
            acc.names.extend(names);
            crate::diag::log(
                "web",
                &format!(
                    "[{label}] 附件上传：第 {}/{} 个落地（{}）{chunks}片 {}ms",
                    index + 1,
                    total,
                    file.name,
                    up_t0.elapsed().as_millis()
                ),
            );
            return Ok(());
        }
        if Instant::now() >= deadline {
            crate::diag::log(
                "web",
                &format!(
                    "[{label}] 附件上传超时（{}）{chunks}片 {}ms",
                    file.name,
                    up_t0.elapsed().as_millis()
                ),
            );
            return Err(AppError::Page(format!(
                "第 {}/{} 个附件（{}）上传超时（90 秒）：页面一直没出现附件卡片",
                index + 1,
                total,
                file.name
            )));
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

#[allow(dead_code)]
pub fn page_step_by(app: &AppHandle, label: &str, action_ref: &str) -> Result<String> {
    let raw = page_eval(app, label, &crate::site_detect::step_js(action_ref))?;
    let json: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| AppError::Platform(format!("翻页结果解析失败：{e}；原文：{raw}")))?;
    if !json.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
        let error = json
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("页面没有给出失败原因");
        return Err(AppError::Platform(format!("翻页失败：{error}")));
    }
    let before = json.get("before").and_then(|v| v.as_str()).unwrap_or_default();
    let after = json.get("after").and_then(|v| v.as_str()).unwrap_or_default();
    crate::diag::log(
        "web",
        &format!("[{label}] 翻页：{before} → {after}"),
    );
    Ok(after.to_string())
}

pub fn page_detect_lines(app: &AppHandle, label: &str) -> Result<Vec<String>> {
    let raw = page_eval(app, label, &crate::site_generic::probe_js())?;
    let snapshot: crate::site_generic::GenericSnapshot = serde_json::from_str(&raw).map_err(|e| {
        AppError::Platform(format!(
            "通用快照解析失败：{e}；原文：{}",
            raw.chars().take(300).collect::<String>()
        ))
    })?;
    crate::diag::log(
        "web",
        &format!(
            "[{label}] 通用识别：{} 块 / {} 节点",
            snapshot.blocks.len(),
            snapshot.nodes.len()
        ),
    );
    Ok(crate::site_generic::snapshot_lines(&snapshot))
}

pub fn page_fetch_bytes(app: &AppHandle, label: &str, url: &str) -> Result<Vec<u8>> {
    use base64::Engine;

    let encoded = serde_json::to_string(url)
        .map_err(|e| AppError::Platform(format!("附件地址序列化失败: {e}")))?;
    page_eval(app, label, &PAGE_FETCH_JS.replace("__URL__", &encoded))?;
    let value = wait_page_state(app, label, "qqFetchState", Duration::from_secs(120))?;
    if !value.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
        let reason = value
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("页面没有给出失败原因");
        return Err(AppError::Platform(format!(
            "在页面里下载附件失败（{url}）：{reason}"
        )));
    }
    let data = value
        .get("data")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AppError::Platform(format!("附件内容为空：{url}")))?;
    let payload = data
        .split_once(',')
        .map(|(_, b64)| b64)
        .ok_or_else(|| AppError::Platform(format!("附件不是 data URL：{url}")))?;
    base64::engine::general_purpose::STANDARD
        .decode(payload)
        .map_err(|e| AppError::Platform(format!("附件 base64 解码失败：{e}")))
}

fn wait_page_state(
    app: &AppHandle,
    label: &str,
    key: &str,
    timeout: Duration,
) -> Result<serde_json::Value> {
    let deadline = Instant::now() + timeout;
    let script = format!("(function () {{ return window.{key} || null; }})()");
    loop {
        let raw = page_eval(app, label, &script)?;
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) {
            if value.get("done").and_then(|v| v.as_bool()).unwrap_or(false) {
                return Ok(value);
            }
        }
        if Instant::now() >= deadline {
            return Err(AppError::Platform(format!(
                "等待页面操作超时（{}s）：{key}",
                timeout.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

pub fn page_resolve_attachment(
    app: &AppHandle,
    label: &str,
    object_id: &str,
) -> Result<(String, String)> {
    let encoded = serde_json::to_string(object_id)
        .map_err(|e| AppError::Platform(format!("附件标识序列化失败: {e}")))?;
    page_eval(
        app,
        label,
        &PAGE_ATTACH_URL_JS.replace("__OID__", &encoded),
    )?;
    let value = wait_page_state(app, label, "qqAttachUrl", Duration::from_secs(60))?;
    if !value.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
        let reason = value
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("页面没有给出失败原因");
        return Err(AppError::Platform(format!(
            "解析附件下载地址失败（{object_id}）：{reason}"
        )));
    }
    let url = value
        .get("url")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let name = value
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if url.is_empty() {
        return Err(AppError::Platform(format!(
            "附件状态接口没有返回下载地址（{object_id}）"
        )));
    }
    Ok((url, name))
}

pub fn window_cookies(
    app: &AppHandle,
    label: &str,
) -> Result<std::collections::BTreeMap<String, String>> {
    let webview = app
        .get_webview(label)
        .ok_or_else(|| AppError::Platform("网页窗口未打开".into()))?;
    let list = webview
        .cookies()
        .map_err(|e| AppError::Platform(format!("读取网页 Cookie 失败: {e}")))?;
    Ok(list
        .into_iter()
        .map(|c| (c.name().to_string(), c.value().to_string()))
        .collect())
}

pub fn page_show_report(app: &AppHandle, label: &str, lines: &[String]) -> Result<()> {
    let json = serde_json::to_string(lines)
        .map_err(|e| AppError::Platform(format!("填答记录序列化失败: {e}")))?;
    page_eval(app, label, &CERT_REPORT_JS.replace("__LINES__", &json))?;
    Ok(())
}
