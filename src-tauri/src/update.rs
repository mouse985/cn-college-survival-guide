//! 客户端版本校验与 Android 应用内更新。
//!
//! ## 本机版本从哪来
//!
//! `app.package_info().version` 是构建时由 **Cargo.toml 的 version** 写进二进制的
//! （`generate_context!` 里是 `env!("CARGO_PKG_VERSION")`），而 Android 的
//! `versionName` 来自 `tauri.conf.json`（Tauri CLI 生成
//! `gen/android/app/tauri.properties`）。两边必须同时改，否则会出现
//! 「界面显示 1.0.1、安装包其实是 1.0.0」这种对不上的情况。
//!
//! ## 为什么校验放在 Rust
//!
//! 前端也能调 `getVersion()`，但那只是一条 IPC；放这里可以直接复用项目的
//! `AppError` / `diag`，并且与登录服务器（`user_auth`）使用同一个域名与错误处理习惯。
//!
//! ## 接口契约
//!
//! `GET /api/qingqian/version/latest?version=<当前版本>` 只有在带上 `version` 时
//! 才返回 `has_update`；不带参数的响应里没有这个字段。所以这里把 `has_update`
//! 当作**必需字段**反序列化——缺字段就报错，而不是 `unwrap_or(false)`：
//! 后者会把「服务端根本没有判断」误读成「没有更新」，强制更新会被静默跳过。
//!
//! ## 下载与安装
//!
//! 完全交给 Android：Kotlin 侧用 `DownloadManager` 下载（应用进程被杀下载也会继续，
//! 完成时系统通知仍在），下载完成后经 `FileProvider` 交给系统安装器。
//! 桌面端走另一条正式线路：安装包地址交给系统浏览器（复用 external_link 的
//! 原生通道），命令返回 `mode=browser`，前端据此不再轮询应用内进度。
//!
//! ## 平台分流
//!
//! `check_update` 携带 `platform`（android / windows），服务端按它过滤版本记录：
//! 安卓包与桌面安装包各自一条更新线路，桌面端不会再拿到安卓 APK 的更新提示。

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::plugin::{Builder, TauriPlugin};
use tauri::{Manager, Wry};

use crate::api::client::error_chain;
use crate::error::{AppError, Result};

/// 与青签用户账号共用的服务器
const API_BASE: &str = "https://www.moonlightaiserver.online";

/// 客户端标识：安卓与桌面是同一个产品的两条发布线路，数据库里的版本记录
/// 分别挂在 client_code=qingqian（青签专用线路，platform 分流）与
/// client_code=qingqian-pc（通用线路，x-client-code 头）下。
#[cfg(target_os = "android")]
const CLIENT_CODE: &str = "qingqian";
#[cfg(not(target_os = "android"))]
const CLIENT_CODE: &str = "qingqian-pc";

/// 更新线路按平台分流：安卓走应用内 APK 下载，桌面走安装包（浏览器下载）。
/// 服务端按 `platform` 过滤 `moon_client_version.platform`，两条线路互不混淆。
#[cfg(target_os = "android")]
const PLATFORM: &str = "android";
#[cfg(not(target_os = "android"))]
const PLATFORM: &str = "windows";

/// 版本查询只是启动时的一次小请求，超时不宜太长，避免拖慢启动
const HTTP_TIMEOUT_SECS: u64 = 10;

/// Kotlin 插件调用的等待上限（enqueue 是同步且很快的，5 秒足够）
#[cfg(target_os = "android")]
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// 前端看到的版本信息
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    /// 服务端最新版本
    pub latest_version: String,
    /// 本机版本（取自安装包，不是前端传来的）
    pub current_version: String,
    pub has_update: bool,
    pub is_force_update: bool,
    pub download_url: String,
    pub changelog: String,
    pub publish_time: String,
}

/// `GET /api/qingqian/version/latest` 的响应
///
/// `current_version` 允许为 null（服务端在没有可比较版本时这样返回），
/// 其余展示字段在契约里始终存在，缺失时保持空串即可；但 `has_update`
/// 和 `latest_version` / `download_url` 是判断更新所必需的，缺失即报错。
#[derive(Debug, Deserialize)]
struct VersionResponse {
    client_code: String,
    latest_version: String,
    #[serde(default)]
    current_version: Option<String>,
    #[serde(default)]
    is_force_update: i64,
    download_url: String,
    #[serde(default)]
    changelog: String,
    #[serde(default)]
    publish_time: String,
    has_update: Option<bool>,
}

/// 服务端错误体：`{ "error": "..." }`
#[derive(Debug, Deserialize)]
struct ErrorBody {
    #[serde(default)]
    error: String,
}

fn http() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
        .build()
        .map_err(|e| AppError::Http(format!("创建 HTTP 客户端失败: {e}")))
}

/// `GET /api/version/latest`（通用线路，`x-client-code` 头路由）的响应
///
/// 与青签专用线路契约不同：没有 `client_code` / `has_update` / `latest_version`
/// 字段，版本号字段叫 `version`；是否有更新由客户端拿本机版本自己比较。
#[derive(Debug, Deserialize)]
struct PcVersionResponse {
    version: String,
    download_url: String,
    #[serde(default)]
    changelog: String,
    #[serde(default)]
    is_force_update: i64,
    #[serde(default)]
    publish_time: String,
}

/// 语义化版本比较：`current < latest` 时返回 true。
/// 按 '.' 分段数值比较，段数不齐按 0 补齐；任一侧解析失败视为服务端数据
/// 问题，直接报错而不是静默当成"没有更新"。
fn is_newer(current: &str, latest: &str) -> Result<bool> {
    let parse = |s: &str| -> Result<Vec<u64>> {
        s.split('.')
            .map(|p| {
                p.trim()
                    .parse::<u64>()
                    .map_err(|e| AppError::Api(format!("版本号无法解析: {s} ({e})")))
            })
            .collect()
    };
    let (a, b) = (parse(current)?, parse(latest)?);
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x != y {
            return Ok(x < y);
        }
    }
    Ok(false)
}

/// 校验是否有新版本：本机版本取自安装包。
///
/// 安卓走青签专用线路（服务端按 platform 分流，返回 has_update）；
/// 桌面走通用线路（x-client-code=qingqian-pc，客户端自己比较版本）。
#[tauri::command]
pub async fn check_update(app: tauri::AppHandle) -> Result<UpdateInfo> {
    let current = app.package_info().version.to_string();

    #[cfg(target_os = "android")]
    return check_update_qingqian(current).await;

    #[cfg(not(target_os = "android"))]
    return check_update_pc(current).await;
}

/// 安卓：青签专用线路，服务端返回 has_update 作为唯一判据
#[cfg(target_os = "android")]
async fn check_update_qingqian(current: String) -> Result<UpdateInfo> {
    let resp = http()?
        .get(format!("{API_BASE}/api/qingqian/version/latest"))
        .query(&[("version", current.as_str()), ("platform", PLATFORM)])
        .send()
        .await
        .map_err(|e| AppError::Http(format!("版本查询失败: {}", error_chain(&e))))?;

    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| AppError::Http(format!("版本查询：读取响应失败: {}", error_chain(&e))))?;

    if !status.is_success() {
        return Err(version_http_error(status, &text));
    }

    let data: VersionResponse = serde_json::from_str(&text)
        .map_err(|e| AppError::Api(format!("版本接口响应解析失败: {e}")))?;

    if data.client_code != CLIENT_CODE {
        return Err(AppError::Api(format!(
            "版本接口返回了别的产品配置：{}",
            data.client_code
        )));
    }

    // 缺 has_update 说明请求没带 version 或服务端契约变了，两种情况都必须暴露出来
    let has_update = data
        .has_update
        .ok_or_else(|| AppError::Api("版本接口没有返回 has_update 字段".into()))?;

    if has_update && data.download_url.is_empty() {
        return Err(AppError::Api(
            "服务端标记了有新版本，但没有给出下载地址".into(),
        ));
    }

    Ok(UpdateInfo {
        latest_version: data.latest_version,
        current_version: data.current_version.unwrap_or(current),
        has_update,
        is_force_update: data.is_force_update != 0,
        download_url: data.download_url,
        changelog: data.changelog,
        publish_time: data.publish_time,
    })
}

/// 桌面：通用线路（x-client-code=qingqian-pc），响应里没有 has_update，
/// 由客户端拿本机版本与服务端版本比较得出
#[cfg(not(target_os = "android"))]
async fn check_update_pc(current: String) -> Result<UpdateInfo> {
    let resp = http()?
        .get(format!("{API_BASE}/api/version/latest"))
        .header("x-client-code", CLIENT_CODE)
        .send()
        .await
        .map_err(|e| AppError::Http(format!("版本查询失败: {}", error_chain(&e))))?;

    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| AppError::Http(format!("版本查询：读取响应失败: {}", error_chain(&e))))?;

    if !status.is_success() {
        return Err(version_http_error(status, &text));
    }

    let data: PcVersionResponse = serde_json::from_str(&text)
        .map_err(|e| AppError::Api(format!("版本接口响应解析失败: {e}")))?;

    if data.version.is_empty() {
        return Err(AppError::Api("版本接口没有返回版本号".into()));
    }
    if data.download_url.is_empty() {
        return Err(AppError::Api("版本接口没有给出下载地址".into()));
    }

    let has_update = is_newer(&current, &data.version)?;

    Ok(UpdateInfo {
        latest_version: data.version,
        current_version: current,
        has_update,
        is_force_update: data.is_force_update != 0,
        download_url: data.download_url,
        changelog: data.changelog,
        publish_time: data.publish_time,
    })
}

/// 非 2xx 时从错误体里取人话，取不到就用 HTTP 状态码
fn version_http_error(status: reqwest::StatusCode, text: &str) -> AppError {
    let message = serde_json::from_str::<ErrorBody>(text)
        .ok()
        .map(|b| b.error)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("服务端返回 HTTP {}", status.as_u16()));
    AppError::Api(message)
}

/// 下载并调起系统安装器（Android），桌面端交给系统浏览器（返回 mode=browser）。
///
/// 命令在「下载已入队」时就返回，不阻塞界面：真正的下载与安装回调都在 Kotlin 侧。
/// 用户再次点击时会优先复用已下载完整的安装包，不会重复消耗流量。
///
/// 返回值告知前端安装通道：`download` = 应用内下载可查进度；`browser` = 已打开
/// 系统浏览器，应用内没有进度可轮询。两种模式都是各平台的正式路径，不存在降级。
#[tauri::command]
pub fn install_update(app: tauri::AppHandle, url: String, version: String) -> Result<serde_json::Value> {
    // 下载地址来自我们自己的 HTTPS 接口，这里只做协议断言：
    // 不允许把 file:// / http:// 之类交给系统安装器。
    if !url.starts_with("https://") {
        return Err(AppError::Update("更新包地址必须是 HTTPS".into()));
    }

    #[cfg(target_os = "android")]
    {
        call(&app, move |plugin| plugin.install(&url, &version))?;
        Ok(serde_json::json!({ "mode": "download" }))
    }

    #[cfg(not(target_os = "android"))]
    {
        // 桌面端没有 DownloadManager / PackageInstaller：把安装包地址交给系统
        // 浏览器，由用户完成下载与安装（与 external_link 同一条原生通道）。
        let _ = &version;
        crate::external_link::open_in_system_browser(&app, &url)?;
        Ok(serde_json::json!({ "mode": "browser" }))
    }
}

/// 读取更新包下载进度（仅 Android）
///
/// 下载本身由系统 DownloadManager 执行，这里只是每秒向前端回一次真实字节数，
/// 不自己维护进度状态，避免和系统下载器各说各话。
#[tauri::command]
pub fn update_progress(app: tauri::AppHandle) -> Result<serde_json::Value> {
    #[cfg(target_os = "android")]
    {
        call(&app, |plugin| plugin.progress())
    }

    #[cfg(not(target_os = "android"))]
    {
        let _ = &app;
        Err(AppError::Update("应用内更新只支持 Android 客户端".into()))
    }
}

#[cfg(target_os = "android")]
pub struct UpdateHandle(tauri::plugin::PluginHandle<Wry>);

#[cfg(target_os = "android")]
impl UpdateHandle {
    fn install(&self, url: &str, version: &str) -> Result<()> {
        self.0
            .run_mobile_plugin::<serde_json::Value>(
                "install",
                serde_json::json!({ "url": url, "version": version }),
            )
            .map(|_| ())
            .map_err(|e| AppError::Update(format!("启动更新下载失败: {e}")))
    }

    fn progress(&self) -> Result<serde_json::Value> {
        self.0
            .run_mobile_plugin::<serde_json::Value>("progress", serde_json::json!({}))
            .map_err(|e| AppError::Update(format!("读取下载进度失败: {e}")))
    }
}

#[cfg(not(target_os = "android"))]
pub struct UpdateHandle;

/// 初始化插件：只注册 Kotlin 宿主类，状态由 AppHandle 管理
pub fn init() -> TauriPlugin<Wry> {
    Builder::new("update")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            {
                let handle = api
                    .register_android_plugin("com.qingqian.app", "UpdatePlugin")
                    .map_err(|e| e.to_string())?;
                app.manage(UpdateHandle(handle));
            }
            #[cfg(not(target_os = "android"))]
            {
                let _ = api;
                app.manage(UpdateHandle);
            }
            Ok(())
        })
        .build()
}

/// 插件调用必须回主线程，这里同步等结果
///
/// 与 `study_overlay::call` 同理：带超时，Activity 已销毁时直接报错，而不是永久挂起。
#[cfg(target_os = "android")]
fn call<R: Send + 'static>(
    app: &tauri::AppHandle,
    f: impl FnOnce(&UpdateHandle) -> Result<R> + Send + 'static,
) -> Result<R> {
    let handle = app.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let result = match handle.try_state::<UpdateHandle>() {
            Some(plugin) => f(&plugin),
            None => Err(AppError::Update("更新插件尚未注册".into())),
        };
        let _ = tx.send(result);
    })
    .map_err(|e| AppError::Update(format!("更新插件调用失败: {e}")))?;
    rx.recv_timeout(CALL_TIMEOUT)
        .map_err(|e| AppError::Update(format!("更新插件结果读取失败: {e}")))?
}
