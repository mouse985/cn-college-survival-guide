use serde::de::DeserializeOwned;
use tauri::{
    plugin::{PluginApi, PluginHandle},
    AppHandle, Runtime,
};

use crate::error::{Error, Result};
use crate::MockStatus;

/// 注册 Kotlin 插件类（com.qingqian.mocklocation.MockLocationPlugin）
pub fn init<R: Runtime, C: DeserializeOwned>(
    _app: &AppHandle<R>,
    api: PluginApi<R, C>,
) -> Result<crate::MockLocation<R>> {
    let handle = api
        .register_android_plugin("com.qingqian.mocklocation", "MockLocationPlugin")
        .map_err(Error::PluginInvoke)?;
    Ok(crate::mobile::MockLocation(handle))
}

/// Android 端 mock location 能力（经由 Kotlin 插件命令）
pub struct MockLocation<R: Runtime>(PluginHandle<R>);

impl<R: Runtime> MockLocation<R> {
    /// 开始注入模拟位置：Kotlin 侧先确认定位运行时权限与「模拟位置信息应用」资格，
    /// 再启动前台服务（未满足条件时直接报错）
    pub fn start(&self, lat: f64, lng: f64) -> Result<()> {
        self.0
            .run_mobile_plugin::<serde_json::Value>(
                "start",
                serde_json::json!({ "lat": lat, "lng": lng }),
            )
            .map_err(Error::PluginInvoke)?;
        Ok(())
    }

    /// 停止注入并清理 test provider
    pub fn stop(&self) -> Result<()> {
        self.0
            .run_mobile_plugin::<serde_json::Value>("stop", serde_json::json!({}))
            .map_err(Error::PluginInvoke)?;
        Ok(())
    }

    /// 当前注入状态（服务是否存活 + 正在注入的坐标）
    pub fn status(&self) -> Result<MockStatus> {
        self.0
            .run_mobile_plugin::<MockStatus>("status", serde_json::json!({}))
            .map_err(Error::PluginInvoke)
    }

    /// 取一次自身真实定位（WGS84）。注入进行中 Kotlin 侧直接报错。
    pub fn locate(&self) -> Result<crate::LocateResult> {
        self.0
            .run_mobile_plugin::<crate::LocateResult>("locate", serde_json::json!({}))
            .map_err(Error::PluginInvoke)
    }

    /// 开启校园跑路线模拟。
    ///
    /// path 是 WGS84 的 (lat, lng) 序列；Kotlin 侧会把它展平成
    /// [lat,lng,lat,lng,...] 再交给前台服务。速度定义域单位为 m/s。
    pub fn start_route(&self, path: &[(f64, f64)], min_speed: f64, max_speed: f64) -> Result<()> {
        let flat: Vec<f64> = path.iter().flat_map(|(lat, lng)| [*lat, *lng]).collect();
        self.0
            .run_mobile_plugin::<serde_json::Value>(
                "startRoute",
                serde_json::json!({
                    "path": flat,
                    "minSpeed": min_speed,
                    "maxSpeed": max_speed,
                }),
            )
            .map_err(Error::PluginInvoke)?;
        Ok(())
    }

    /// 暂停推进（坐标停在原地，注入不中断）
    pub fn pause_route(&self) -> Result<()> {
        self.0
            .run_mobile_plugin::<serde_json::Value>("pauseRoute", serde_json::json!({}))
            .map_err(Error::PluginInvoke)?;
        Ok(())
    }

    /// 继续推进
    pub fn resume_route(&self) -> Result<()> {
        self.0
            .run_mobile_plugin::<serde_json::Value>("resumeRoute", serde_json::json!({}))
            .map_err(Error::PluginInvoke)?;
        Ok(())
    }

    /// 校园跑运行状态（尚未开始过路线时 running = false）
    pub fn route_status(&self) -> Result<crate::RouteStatus> {
        self.0
            .run_mobile_plugin::<crate::RouteStatus>("routeStatus", serde_json::json!({}))
            .map_err(Error::PluginInvoke)
    }
}
