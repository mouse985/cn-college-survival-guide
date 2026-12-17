//! 安卓端平台实现：把网页/认证/登录交给原生 Activity。
//!
//! 安卓没有独立浏览窗口，登录态由宿主 App 持有；摄像头替身脚本随 Intent 下发。

use tauri::{plugin::PluginHandle, Wry};

use crate::error::{AppError, Result};
use crate::platform::BROWSER_HOME;

pub struct PlatformWeb(pub(super) PluginHandle<Wry>);

/// 安卓侧要随 Intent 交给原生 Activity 的摄像头替身脚本。
///
/// 没有底片就是空串：Activity 见到空串直接跳过，页面照常向真摄像头要流
/// （比顶一片黑上去强）。脚本体积由 facecam.rs 压在几十 KB，能过 binder 事务上限。
fn facecam_script(app: &tauri::AppHandle<Wry>, account: &str) -> String {
    crate::facecam::init_script(app, account).unwrap_or_default()
}

/// 直通播放注入脚本：腾讯视频与 B 站两条链路各自起回环代理，把两份按钮脚本
/// 拼成一份交给原生 Activity，由它在每个文档起始注入。
///
/// 为什么不按「打开时的地址」挑一条：安卓内置浏览器只是一个 WebView，注入只在
/// Activity 打开时发生一次，而用户经常先落在站点首页或搜索结果页、再点进播放页。
/// 两份脚本开头都会判断域名与播放页路径，不在目标页直接返回，所以整份注入到任何
/// 页面都没有副作用。某条链路代理起不来就只丢那一段，页面照常浏览、刷课、刷题。
fn boost_script() -> String {
    let mut js = String::new();
    match crate::txvip::ensure_port() {
        Ok(port) => js.push_str(&crate::txvip::android_script(port)),
        Err(e) => crate::diag::log("web", &format!("腾讯直通播放代理起不来: {e}")),
    }
    match crate::bilivip::ensure_port() {
        Ok(port) => js.push_str(&crate::bilivip::android_script(port)),
        Err(e) => crate::diag::log("web", &format!("B 站直通播放代理起不来: {e}")),
    }
    js
}

impl PlatformWeb {
    /// 安卓端没有多标签浏览器，考试直达的「按标签轮询页面」无处落地
    pub(super) fn browser_authed(
        &self,
        _url: &str,
        _cookies: &str,
        _account: &str,
        _platform: crate::models::Platform,
    ) -> Result<String> {
        Err(AppError::Platform(
            "考试直达依赖桌面端内置浏览器的标签，手机端请直接用学习通 App".into(),
        ))
    }

    pub(super) fn login(&self, url: &str) -> Result<(String, std::collections::BTreeMap<String, String>)> {
        let ret = self
            .0
            .run_mobile_plugin::<serde_json::Value>("login", serde_json::json!({ "url": url }))
            .map_err(|e| AppError::Platform(e.to_string()))?;
        let cookies = ret
            .get("cookies")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| AppError::Platform("网页登录未取到登录信息".into()))?;
        // 安卓端由 Kotlin 侧持有页面存储，本地先给空快照
        Ok((cookies, std::collections::BTreeMap::new()))
    }

    /// 安卓端的登录态由原生 Activity 体系持有，登录身份无需在 Rust 侧搬目录
    pub(super) fn adopt_login_profile(&self, _uid: &str) -> Result<()> {
        Ok(())
    }

    pub(super) fn browse(&self, url: &str, account: &str) -> Result<()> {
        // 内置浏览器也带摄像头替身：认证/签到流程里经常在浏览态里就地取流，
        // 少一处注入就是一处「安卓端摄像头黑屏」
        let facecam = facecam_script(self.0.app(), account);
        // 腾讯视频 / B 站番剧：把「青签直通播放」按钮脚本一起带过去
        let boost = boost_script();
        self.0
            .run_mobile_plugin::<serde_json::Value>(
                "browse",
                serde_json::json!({ "url": url, "facecam": facecam, "boost": boost }),
            )
            .map_err(|e| AppError::Platform(e.to_string()))?;
        Ok(())
    }

    /// 地址栏本地导航留下的平台（浏览 Activity 写入），前端回到前台后取走。
    pub(super) fn take_pending_platform(&self) -> Result<Option<String>> {
        let ret = self
            .0
            .run_mobile_plugin::<serde_json::Value>("takePendingPlatform", serde_json::json!({}))
            .map_err(|e| AppError::Platform(e.to_string()))?;
        Ok(ret
            .get("platform")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string))
    }

    pub(super) fn browser(&self, url: &str, account: &str) -> Result<()> {
        let target = if url.trim().is_empty() {
            BROWSER_HOME
        } else {
            url
        };
        self.browse(target, account)
    }

    pub(super) fn cert(
        &self,
        url: &str,
        cookies: &str,
        token: &str,
        account: &str,
        _platform: crate::models::Platform,
    ) -> Result<()> {
        // 认证页是人脸核验的主战场：把替身脚本一起交给原生 Activity，
        // 由它在 document-start 注入（安卓端此前完全没有这一步，
        // facecam.rs 整段只编在 Windows 上，所以安卓端人脸一直走真摄像头）
        let facecam = facecam_script(self.0.app(), account);
        self.0
            .run_mobile_plugin::<serde_json::Value>(
                "cert",
                serde_json::json!({ "url": url, "cookies": cookies, "token": token, "facecam": facecam }),
            )
            .map_err(|e| AppError::Platform(e.to_string()))?;
        Ok(())
    }

    pub(super) fn captcha(
        &self,
        url: &str,
        cookies: &str,
        _platform: crate::models::Platform,
        _account: &str,
    ) -> Result<String> {
        let ret = self
            .0
            .run_mobile_plugin::<serde_json::Value>(
                "captcha",
                serde_json::json!({ "url": url, "cookies": cookies }),
            )
            .map_err(|e| AppError::Platform(e.to_string()))?;
        ret.get("cookies")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| AppError::Platform("验证码验证未取到登录信息".into()))
    }
}
