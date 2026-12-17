//! Windows 端平台实现：WebView2 窗口、页内写回与浏览增强。

mod frame;
mod geo;
mod nav;
mod page;
mod scripts;
mod window;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use tauri::AppHandle;

use crate::error::{AppError, Result};

use scripts::DONE_MARK;
use window::{
    build_window, clear_disk_cache, format_cookies, inject_cookies, parse_url, window_alive,
    Profile,
};

pub use frame::{frame_eval, frame_urls};
pub use geo::refresh_mock_geolocation;
pub(crate) use geo::mock_geo_script;
pub use page::{
    dump_dom_path, install_page_bridge, page_click_option, page_detect, page_detect_all,
    page_detect_in, page_detect_lines, page_eval, page_fetch_bytes, page_glow,
    page_resolve_attachment, page_set_code, page_set_fields, page_set_prose, page_show_report,
    page_step_by, page_upload_files, window_cookies, UploadOutcome,
};
pub use window::BROWSE_WINDOW;
pub(crate) use page::{boot_script, cert_boot_script, watch_extra_tab};

/// 给多标签浏览器的一个标签注入整套 cookie（认证/考试直达用）
///
/// 标签是 child webview，不是顶层窗口，所以这里走通用注入入口。
pub(crate) fn inject_cookies_webview(
    webview: &tauri::Webview<tauri::Wry>,
    url: &str,
    cookies: &str,
) -> Result<()> {
    window::inject_cookies(webview, url, cookies)
}

/// 给内置浏览器的一个标签装「答题中拦手动跳页」闸门
pub(crate) fn install_browser_tab_guard(webview: &tauri::Webview<tauri::Wry>) -> Result<()> {
    nav::install_navigation_guard(webview)
}

/// 认证/考试标签伪装桌面 Chrome 时配套的 navigator 脚本
pub(crate) fn desktop_ua_script() -> &'static str {
    scripts::DESKTOP_UA_JS
}

pub struct PlatformWeb {
    app: AppHandle,
}

impl PlatformWeb {
    pub(super) fn new(app: AppHandle) -> Self {
        Self { app }
    }

    pub(super) fn browse(&self, url: &str, _account: &str) -> Result<()> {
        // 公告/协议这类浏览不绑定任何平台账号：已登录青签用账号的浏览身份，
        // 未登录退化为无痕
        let window = build_window(&self.app, BROWSE_WINDOW, false, true, Profile::Account, None)?;
        clear_disk_cache(&window, "");
        window
            .navigate(parse_url(url)?)
            .map_err(|e| AppError::Platform(format!("打开网页失败: {e}")))
    }

    pub(super) fn cert(
        &self,
        url: &str,
        _cookies: &str,
        _token: &str,
        account: &str,
        platform: crate::models::Platform,
    ) -> Result<()> {
        // 认证/考试页开在内置浏览器的一个标签里：身份用平台账号节点自己的
        // WebView2 目录（登录时那份身份整体搬进来的），cookie / localStorage /
        // 设备指纹全部延续，登录态天然保留；标签自带页内触发点（小白点 / Alt+G），
        // 智能体能像操作普通网页一样接管它。
        let profile =
            crate::paths::platform_dir(crate::paths::current_account()?, platform, account)?
                .join("webview");
        crate::diag::log(
            "web",
            &format!("账号 {account}：用平台账号节点身份在内置浏览器打开认证页 {url}"),
        );
        crate::browser::open_tab(
            &self.app,
            crate::browser::TabSpec {
                url,
                profile: Some(profile),
                cookies: None,
                // 人才呀认证页的人脸核验跑在子 frame 里，必须覆盖所有 frame
                all_frames: crate::facecam::init_script(&self.app, account),
            },
        )?;
        Ok(())
    }

    pub(super) fn browser(&self, url: &str, _account: &str) -> Result<()> {
        // 多标签浏览器：顶部自有工具栏 + 每标签一个内容 webview，工具栏不压页面
        crate::diag::log("web", &format!("内置浏览器打开 {url}"));
        crate::browser::open(&self.app, url)
    }

    /// 带登录态打开内置浏览器（入口 7 考试直达用），返回标签 label。
    ///
    /// 考试页开成内置浏览器的一个标签：一份可丢弃的临时身份 + 进页前注入本账号
    /// 整套 Cookie。凭据只有平台账号节点一处，别的账号的登录态不在这个标签里。
    pub(super) fn browser_authed(
        &self,
        url: &str,
        cookies: &str,
        account: &str,
        platform: crate::models::Platform,
    ) -> Result<String> {
        let scratch = format!("browser-{}-{account}", platform.slug());
        crate::diag::log("web", &format!("内置浏览器（注入登录态）导航到 {url}"));
        crate::browser::open_tab(
            &self.app,
            crate::browser::TabSpec {
                url,
                profile: Some(crate::paths::webview_scratch(&scratch)?),
                cookies: Some(cookies),
                all_frames: None,
            },
        )
    }

    /// 把刚完成登录的临时身份整体归入平台账号节点。
    ///
    /// 登录时 uid 还未知，只能用一份临时身份（`incognito/login`）；uid 拿到后
    /// 把这份 WebView2 身份整个搬进 `platforms/<平台>/<uid>/webview`，从此
    /// 节点目录就是该账号的浏览器身份。重复登录时整体替换旧身份。
    pub(super) fn adopt_login_profile(&self, uid: &str) -> Result<()> {
        let from = crate::paths::incognito()?.join("login");
        if !from.is_dir() {
            return Err(AppError::Platform(
                "登录用的临时身份不存在，无法归档到平台账号节点".into(),
            ));
        }
        let to = crate::paths::platform_dir(
            crate::paths::current_account()?,
            crate::models::Platform::RenCaiYa,
            uid,
        )?
        .join("webview");
        // 重复登录整体替换：旧身份先删干净，避免新旧文件混杂
        if to.exists() {
            std::fs::remove_dir_all(&to)
                .map_err(|e| AppError::Platform(format!("删除旧的账号身份失败：{e}")))?;
        }
        // 登录窗口虽已关闭，WebView2 的浏览器进程可能还短暂占用该目录，
        // 同盘 rename 会报占用；给它一点时间释放后重试，仍不行再走跨盘搬运。
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            match std::fs::rename(&from, &to) {
                Ok(()) => break,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(300));
                }
                Err(_) => {
                    crate::paths::move_dir(&from, &to)?;
                    break;
                }
            }
        }
        crate::diag::log(
            "web",
            &format!("账号 {uid}：登录身份已整体归入平台账号节点"),
        );
        Ok(())
    }

    /// 网页登录：把整套 cookie + localStorage 抓回来交给调用方，并关掉登录窗口。
    ///
    /// uid 未知时只能用一份临时身份登录；调用方核实 uid 后调
    /// [`Self::adopt_login_profile`] 把这份临时身份整体归入平台账号节点，
    /// 节点目录从此就是该账号的 WebView2 身份。
    pub(super) fn login(&self, url: &str) -> Result<(String, BTreeMap<String, String>)> {
        let label = "platform-web-login";
        // 每次登录都用一份干净的临时身份：上一次没归档的残留不能混进来
        let profile = crate::paths::incognito()?.join("login");
        if profile.exists() {
            std::fs::remove_dir_all(&profile)
                .map_err(|e| AppError::Platform(format!("清空上一次登录的临时身份失败：{e}")))?;
        }
        let window = build_window(&self.app, label, false, false, Profile::Incognito("login"), None)?;
        window
            .navigate(parse_url(url)?)
            .map_err(|e| AppError::Platform(format!("打开登录页失败: {e}")))?;

        let deadline = Instant::now() + Duration::from_secs(600);
        // token 出现的时间：出现后还要等站点跳到目标页（ims）再抓 cookie
        let mut token_seen: Option<Instant> = None;
        loop {
            if !window_alive(&self.app, label) {
                return Err(AppError::Platform("登录窗口被关闭，未完成登录".into()));
            }
            let here = window.url().map(|u| u.to_string()).unwrap_or_default();
            if let Ok(list) = window.cookies() {
                let has_token = list
                    .iter()
                    .any(|c| c.name() == "token" && !c.value().is_empty());
                if has_token {
                    if token_seen.is_none() {
                        token_seen = Some(Instant::now());
                    }
                    // 关键：一定要等站点从登录页跳到目标页（ims）之后再抓。
                    // 登录页上 window.cookies() 只回 sso 域的 cookie，ims 主机级的
                    // 会话 cookie 还没写下来；此时抓的 jar 缺项，认证页必被踢。
                    let landed = !here.contains("/user/login") && !here.contains("sso.");
                    let waited = token_seen.map(|t| t.elapsed()).unwrap_or_default();
                    if landed || waited >= Duration::from_secs(60) {
                        let text = format_cookies(&list);
                        // 站点跳到目标页后，页面会把自己的会话写进 localStorage；
                        // 给 SPA 一点时间落盘，再把 localStorage 快照一并抓走。
                        // 人才呀 ims 端判登录用的是页面自写的 localStorage，
                        // 只存 cookie 不够（实测被踢回登录页）。
                        let mut local_storage = BTreeMap::new();
                        if landed {
                            // 站点跳到目标页后，页面脚本会把会话写进 localStorage；
                            // 轮询几次直到读到非空，避免 SPA 还没落盘就抓成空。
                            for _ in 0..10 {
                                std::thread::sleep(Duration::from_millis(300));
                                if let Ok(json) = page_eval(
                                    &self.app,
                                    label,
                                    "Object.assign({}, window.localStorage)",
                                ) {
                                    if let Ok(map) =
                                        serde_json::from_str::<BTreeMap<String, String>>(&json)
                                    {
                                        if !map.is_empty() {
                                            local_storage = map;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        // 先关窗再返回：登录窗口的身份用完即弃，只把凭据交给调用方
                        let _ = window.close();
                        for _ in 0..50 {
                            if !window_alive(&self.app, label) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        crate::diag::log(
                            "web",
                            &format!(
                                "网页登录完成（{}），整套 cookie + localStorage({} 项) 已取回，写入平台账号节点",
                                if landed { "已落到目标页" } else { "等待跳转超时，按当前页取" },
                                local_storage.len()
                            ),
                        );
                        return Ok((text, local_storage));
                    }
                }
            }
            if Instant::now() >= deadline {
                let _ = window.close();
                return Err(AppError::Platform("网页登录超时（10 分钟）".into()));
            }
            std::thread::sleep(Duration::from_millis(400));
        }
    }

    /// 验证码窗口：用可丢弃的临时身份，进页前注入本账号整套 cookie。
    /// 验证码通过后站点写下的 cookie 从窗口读回来，由调用方合并进会话。
    pub(super) fn captcha(
        &self,
        url: &str,
        cookies: &str,
        platform: crate::models::Platform,
        account: &str,
    ) -> Result<String> {
        let label = "platform-web-captcha";
        let scratch = format!("captcha-{}-{account}", platform.slug());
        let window = build_window(
            &self.app,
            label,
            true,
            false,
            Profile::Scratch(&scratch),
            None,
        )?;
        inject_cookies(&window, url, cookies)?;
        window
            .navigate(parse_url(url)?)
            .map_err(|e| AppError::Platform(format!("打开验证页失败: {e}")))?;

        let mut last = String::new();
        loop {
            if !window_alive(&self.app, label) {
                break;
            }
            if let Ok(list) = window.cookies() {
                last = format_cookies(&list);
            }
            if let Ok(title) = window.title() {
                if title.contains(DONE_MARK) {
                    let text = format_cookies(&window.cookies().unwrap_or_default());
                    let _ = window.close();
                    return Ok(text);
                }
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        if last.is_empty() {
            return Err(AppError::Platform("验证窗口关闭前没有读到登录信息".into()));
        }
        Ok(last)
    }
}
