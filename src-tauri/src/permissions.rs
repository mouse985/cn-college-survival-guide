//! permissions：启动自检用的一组权限探针。
//!
//! 与 `study_overlay` 的区别：那边问的是「现在能不能开始刷课」，缺失就当场失败；
//! 这边问的是「后台还能活多久」，缺失不会让功能立刻坏掉，但会让进程在十来分钟后
//! 被系统收走（2026-11-06 的 `recent-task-trimmed` 取证：Activity 被 trim 后
//! 100ms 内整个进程消失，悬浮窗一起没了）。
//!
//! ## 三态而不是布尔
//!
//! 系统只对 `SYSTEM_ALERT_WINDOW`、通知、电池优化提供查询 API。MIUI 的自启动、
//! 后台弹出界面**没有任何可读接口**，只能引导用户去设置页手动改。因此 Kotlin 侧
//! 返回 `granted` / `denied` / `unknown` 三态，`unknown` 由前端按「首次运行引导一次」
//! 处理，不能自己猜。

use crate::error::{AppError, Result};
use tauri::{
    Manager, Wry,
    plugin::{Builder, TauriPlugin},
};

/// 插件通道的等待上限
///
/// 跳系统设置页本身很快，但 Activity 正在切换时主线程可能排队；
/// 卡住不如直接报错，让用户自己看到「打开设置页失败」。
const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

#[cfg(target_os = "android")]
pub struct Permissions(tauri::plugin::PluginHandle<Wry>);

#[cfg(target_os = "android")]
impl Permissions {
    fn snapshot(&self) -> Result<serde_json::Value> {
        self.0
            .run_mobile_plugin::<serde_json::Value>("snapshot", serde_json::json!({}))
            .map_err(|e| AppError::Permission(format!("读取权限状态失败: {e}")))
    }

    fn request(&self, kind: &str) -> Result<()> {
        self.0
            .run_mobile_plugin::<serde_json::Value>("request", serde_json::json!({ "kind": kind }))
            .map(|_| ())
            .map_err(|e| AppError::Permission(e.to_string()))
    }
}

#[cfg(not(target_os = "android"))]
pub struct Permissions;

#[cfg(not(target_os = "android"))]
impl Permissions {
    /// 桌面端没有这些系统级开关，返回空对象让前端直接跳过
    fn snapshot(&self) -> Result<serde_json::Value> {
        Ok(serde_json::json!({}))
    }

    fn request(&self, _kind: &str) -> Result<()> {
        Ok(())
    }
}

pub fn init() -> TauriPlugin<Wry> {
    Builder::new("permissions")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            {
                let handle = api
                    .register_android_plugin("com.qingqian.app", "PermissionPlugin")
                    .map_err(|e| e.to_string())?;
                app.manage(Permissions(handle));
            }
            #[cfg(not(target_os = "android"))]
            {
                let _ = api;
                app.manage(Permissions);
            }
            Ok(())
        })
        .build()
}

/// 插件调用必须回主线程，这里同步等结果（理由同 `study_overlay::call`）
fn call<R: Send + 'static>(
    app: &tauri::AppHandle,
    f: impl FnOnce(&Permissions) -> Result<R> + Send + 'static,
) -> Result<R> {
    let handle = app.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(f(&handle.state::<Permissions>()));
    })
    .map_err(|e| AppError::Permission(format!("权限探针调用失败: {e}")))?;
    rx.recv_timeout(CALL_TIMEOUT)
        .map_err(|e| AppError::Permission(format!("权限探针结果读取失败: {e}")))?
}

/// 一次性读取所有权限的当前状态（granted / denied / unknown）
#[tauri::command]
pub fn permission_snapshot(app: tauri::AppHandle) -> Result<serde_json::Value> {
    call(&app, |probe| probe.snapshot())
}

/// 打开某一项对应的系统设置页
#[tauri::command]
pub fn permission_request(app: tauri::AppHandle, kind: String) -> Result<()> {
    call(&app, move |probe| probe.request(&kind))
}
