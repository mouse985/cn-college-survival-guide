//! mock-location：位置能力插件
//!
//! - Android：Kotlin 前台服务持续把指定坐标注入系统 GPS
//!   （LocationManager test provider），所有 APP（含学习通）读到的定位即该坐标。
//! - Windows：没有系统级注入接口，只保存进程内模拟坐标，并读取本机真实定位；
//!   模拟坐标由应用层注入内置浏览器的 `navigator.geolocation`。

use tauri::{
    plugin::{Builder, TauriPlugin},
    Manager, Runtime,
};

mod error;

#[cfg(target_os = "android")]
mod mobile;
#[cfg(not(target_os = "android"))]
mod desktop;

pub use error::{Error, Result, ROUTE_UNSUPPORTED};

/// 当前注入状态（Kotlin status 命令返回）
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct MockStatus {
    pub mocking: bool,
    pub lat: f64,
    pub lng: f64,
    /// 注入循环最近一次异常；None = 正常
    #[serde(default, rename = "lastError")]
    pub last_error: Option<String>,
}

/// Kotlin locate 命令返回：自身真实位置（WGS84）
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct LocateResult {
    pub lat: f64,
    pub lng: f64,
}

/// 校园跑运行状态（Kotlin routeStatus 命令返回，WGS84）
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct RouteStatus {
    pub running: bool,
    pub paused: bool,
    /// 会话是否仍然有效（已落盘、等待/正在被闹钟复活）。
    /// running=false 且 enabled=true 表示服务刚被系统回收、正在复活窗口内。
    #[serde(default)]
    pub enabled: bool,
    pub lat: f64,
    pub lng: f64,
    /// 圈内已跑里程（米）
    pub traveled: f64,
    /// 折线总长（米）
    pub total: f64,
    /// 已完成整圈数
    #[serde(default)]
    pub lap: u32,
    /// 当前瞬时速度（m/s）
    pub speed: f64,
    /// 注入循环最近一次异常；None = 正常
    #[serde(default, rename = "lastError")]
    pub last_error: Option<String>,
}

#[cfg(target_os = "android")]
pub use mobile::MockLocation;
#[cfg(not(target_os = "android"))]
pub use desktop::MockLocation;

/// Extensions to [`tauri::App`] / [`tauri::AppHandle`] to access the mock-location APIs.
pub trait MockLocationExt<R: Runtime> {
    fn mock_location(&self) -> &MockLocation<R>;
}

impl<R: Runtime, T: Manager<R>> MockLocationExt<R> for T {
    fn mock_location(&self) -> &MockLocation<R> {
        self.state::<MockLocation<R>>().inner()
    }
}

/// 初始化插件（应用侧 `.plugin(mock_location::init())`）
pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("mock-location")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            let mock_location = mobile::init(app, api)?;
            #[cfg(not(target_os = "android"))]
            let mock_location = {
                let _ = (app, api);
                desktop::MockLocation::<R>::new()
            };
            app.manage(mock_location);
            Ok(())
        })
        .build()
}
