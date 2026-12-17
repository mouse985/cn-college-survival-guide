//! 其他桌面平台（Linux 等）的桩：网页能力未实现时明确报错，不伪造成功。

use tauri::AppHandle;

use crate::error::{AppError, Result};

pub struct PlatformWeb;

impl PlatformWeb {
    pub(super) fn browse(&self, _url: &str, _account: &str) -> Result<()> {
        Err(AppError::Platform("内置浏览器仅安卓/Windows 端可用".into()))
    }

    pub(super) fn browser(&self, _url: &str, _account: &str) -> Result<()> {
        Err(AppError::Platform("内置浏览器仅安卓/Windows 端可用".into()))
    }

    pub(super) fn browser_authed(
        &self,
        _url: &str,
        _cookies: &str,
        _account: &str,
        _platform: crate::models::Platform,
    ) -> Result<String> {
        Err(AppError::Platform("内置浏览器仅安卓/Windows 端可用".into()))
    }

    pub(super) fn login(
        &self,
        _url: &str,
    ) -> Result<(String, std::collections::BTreeMap<String, String>)> {
        Err(AppError::Platform("网页登录仅安卓/Windows 端可用".into()))
    }

    pub(super) fn adopt_login_profile(&self, _uid: &str) -> Result<()> {
        Err(AppError::Platform("登录身份归档仅 Windows 端可用".into()))
    }

    pub(super) fn captcha(
        &self,
        _url: &str,
        _cookies: &str,
        _platform: crate::models::Platform,
        _account: &str,
    ) -> Result<String> {
        Err(AppError::Platform("验证码验证仅安卓/Windows 端可用".into()))
    }

    pub(super) fn cert(
        &self,
        _url: &str,
        _cookies: &str,
        _token: &str,
        _account: &str,
        _platform: crate::models::Platform,
    ) -> Result<()> {
        Err(AppError::Platform("认证答题页仅安卓/Windows 端可用".into()))
    }
}

/// Linux 暂无页内抓取实现：不注入桥。
///
/// `agent/web.rs` 的约定是「未注入时 B 档直接跳过」，之后 C 档（headless）
/// 在 Linux 找不到浏览器会明确报错——不在这里伪造成功。
pub fn install_page_bridge(_app: &AppHandle) {
    crate::diag::log(
        "web",
        "页内桥：当前平台未实现，B 档跳过（C 档需本机有 Chromium 内核浏览器）",
    );
}
