//! ad-guard：安卓端防广告守卫的主进程侧插件。
//!
//! 真正的识别与点击跑在独立 `:guard` 进程的无障碍服务里（Kotlin
//! `AdGuardService`），本模块只做三件事：
//!
//! 1. 把 Kotlin 插件 `AdGuardPlugin` 注册进 Tauri；
//! 2. 暴露 `adguard_*` 命令给设置页（快照 / 开关 / 打开系统设置 / 清空统计）；
//! 3. 桌面端返回固定的空快照——桌面没有系统级无障碍服务，设置页也不会露出入口。
//!
//! 跨进程的数据交换全部走 `filesDir/ad_guard/*.json`，由 Kotlin 两侧自行读写；
//! 这里不碰文件，也不缓存任何状态。

use crate::error::{AppError, Result};
use tauri::{
    Manager, Wry,
    plugin::{Builder, TauriPlugin},
};

/// 插件通道的等待上限。
///
/// 这些命令都是读写一个小文件或跳系统设置页，正常几毫秒；主线程排队时
/// 卡住不如直接报错，让用户看到「读取防广告状态失败」。
const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

#[cfg(target_os = "android")]
pub struct AdGuard(tauri::plugin::PluginHandle<Wry>);

#[cfg(target_os = "android")]
impl AdGuard {
    fn snapshot(&self) -> Result<serde_json::Value> {
        self.0
            .run_mobile_plugin::<serde_json::Value>("snapshot", serde_json::json!({}))
            .map_err(|e| AppError::Permission(format!("读取防广告状态失败: {e}")))
    }

    fn set_enabled(&self, enabled: bool) -> Result<serde_json::Value> {
        self.0
            .run_mobile_plugin::<serde_json::Value>(
                "setEnabled",
                serde_json::json!({ "enabled": enabled }),
            )
            .map_err(|e| AppError::Permission(format!("保存防广告开关失败: {e}")))
    }

    fn request(&self, kind: &str) -> Result<()> {
        self.0
            .run_mobile_plugin::<serde_json::Value>("request", serde_json::json!({ "kind": kind }))
            .map(|_| ())
            .map_err(|e| AppError::Permission(e.to_string()))
    }

    fn clear_stats(&self) -> Result<()> {
        self.0
            .run_mobile_plugin::<serde_json::Value>("clearStats", serde_json::json!({}))
            .map(|_| ())
            .map_err(|e| AppError::Permission(format!("清空防广告统计失败: {e}")))
    }
}

#[cfg(not(target_os = "android"))]
pub struct AdGuard;

#[cfg(not(target_os = "android"))]
impl AdGuard {
    /// 桌面端没有无障碍服务；返回与安卓同构的空快照，前端类型不用分叉
    fn snapshot(&self) -> Result<serde_json::Value> {
        Ok(serde_json::json!({
            "enabled": false,
            "serviceEnabled": false,
            "shakeGuard": true,
            "rulesVersion": "desktop",
            "stats": {
                "clicked": 0,
                "failed": 0,
                "emptyTree": 0,
                "jumpBack": 0,
                "lastAt": 0,
                "byPackage": {}
            }
        }))
    }

    fn set_enabled(&self, enabled: bool) -> Result<serde_json::Value> {
        Ok(serde_json::json!({ "enabled": enabled }))
    }

    fn request(&self, _kind: &str) -> Result<()> {
        Ok(())
    }

    fn clear_stats(&self) -> Result<()> {
        Ok(())
    }
}

pub fn init() -> TauriPlugin<Wry> {
    Builder::new("ad-guard")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            {
                let handle = api
                    .register_android_plugin("com.qingqian.app", "AdGuardPlugin")
                    .map_err(|e| e.to_string())?;
                app.manage(AdGuard(handle));
            }
            #[cfg(not(target_os = "android"))]
            {
                let _ = api;
                app.manage(AdGuard);
            }
            Ok(())
        })
        .build()
}

/// 插件调用必须回主线程，这里同步等结果（理由同 `permissions::call`）
fn call<R: Send + 'static>(
    app: &tauri::AppHandle,
    f: impl FnOnce(&AdGuard) -> Result<R> + Send + 'static,
) -> Result<R> {
    let handle = app.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(f(&handle.state::<AdGuard>()));
    })
    .map_err(|e| AppError::Permission(format!("防广告插件调用失败: {e}")))?;
    rx.recv_timeout(CALL_TIMEOUT)
        .map_err(|e| AppError::Permission(format!("防广告插件结果读取失败: {e}")))?
}

/// 读取设置、系统无障碍绑定状态与本机统计
#[tauri::command]
pub fn adguard_snapshot(app: tauri::AppHandle) -> Result<serde_json::Value> {
    call(&app, |plugin| plugin.snapshot())
}

/// 保存防广告总开关（不改变系统无障碍绑定；未授权时前端继续显示引导）
#[tauri::command]
pub fn adguard_set_enabled(
    app: tauri::AppHandle,
    enabled: bool,
) -> Result<serde_json::Value> {
    call(&app, move |plugin| plugin.set_enabled(enabled))
}

/// 打开系统设置页：`accessibility` 或 `appDetails`
#[tauri::command]
pub fn adguard_request(app: tauri::AppHandle, kind: String) -> Result<()> {
    call(&app, move |plugin| plugin.request(&kind))
}

/// 清空本机统计（不影响开关与规则）
#[tauri::command]
pub fn adguard_clear_stats(app: tauri::AppHandle) -> Result<()> {
    call(&app, move |plugin| plugin.clear_stats())
}
