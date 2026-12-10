//! sign-notify：把后台监控发现的签到活动发到系统通知栏。
//!
//! Android 侧由宿主 App 模块的 SignNotifyPlugin 负责建通知渠道、弹通知、
//! 以及把「通知被点击」留下的签到 key 交还前端做页面跳转。

use tauri::{
    AppHandle, Manager, Wry,
    plugin::{Builder, TauriPlugin},
};

use crate::error::{AppError, Result};

#[cfg(target_os = "android")]
pub struct SignNotify(tauri::plugin::PluginHandle<Wry>);

#[cfg(target_os = "android")]
impl SignNotify {
    fn notify(&self, key: &str, title: &str, body: &str) -> Result<()> {
        self.0
            .run_mobile_plugin::<serde_json::Value>(
                "notify",
                serde_json::json!({ "key": key, "title": title, "body": body }),
            )
            .map(|_| ())
            .map_err(|e| AppError::Platform(format!("发送系统通知失败: {e}")))
    }

    fn take_pending(&self) -> Result<Option<String>> {
        let ret = self
            .0
            .run_mobile_plugin::<serde_json::Value>("takePendingKey", serde_json::json!({}))
            .map_err(|e| AppError::Platform(format!("读取通知跳转失败: {e}")))?;
        Ok(ret
            .get("key")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string))
    }
}

#[cfg(not(target_os = "android"))]
pub struct SignNotify {
    app: AppHandle,
}

#[cfg(not(target_os = "android"))]
impl SignNotify {
    fn notify(&self, _key: &str, title: &str, body: &str) -> Result<()> {
        #[cfg(target_os = "windows")]
        {
            use tauri_plugin_notification::NotificationExt;
            self.app
                .notification()
                .builder()
                .title(title)
                .body(body)
                .show()
                .map_err(|e| AppError::Platform(format!("发送系统通知失败: {e}")))?;
        }
        Ok(())
    }

    /// 桌面端的通知点击回调暂不可用：通知页本身就常驻应用内，不需要额外跳转
    fn take_pending(&self) -> Result<Option<String>> {
        Ok(None)
    }
}

/// 初始化插件：只注册 Kotlin 宿主类，无其它状态
pub fn init() -> TauriPlugin<Wry> {
    Builder::new("sign-notify")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            {
                let handle = api
                    .register_android_plugin("com.qingqian.app", "SignNotifyPlugin")
                    .map_err(|e| e.to_string())?;
                app.manage(SignNotify(handle));
            }
            #[cfg(not(target_os = "android"))]
            {
                let _ = api;
                app.manage(SignNotify {
                    app: app.app_handle().clone(),
                });
            }
            Ok(())
        })
        .build()
}

/// 发系统通知。插件调用必须回主线程，所以这里只做投递，不等结果。
pub fn push(app: &AppHandle, key: &str, title: &str, body: &str) {
    let handle = app.clone();
    let key = key.to_string();
    let title = title.to_string();
    let body = body.to_string();
    let _ = app.run_on_main_thread(move || {
        if let Err(e) = handle.state::<SignNotify>().notify(&key, &title, &body) {
            eprintln!("[签到通知] {e}");
        }
    });
}

/// 取走通知栏点击留下的签到 key（前端启动或回到前台时调用）
pub async fn take_pending(app: &AppHandle) -> Result<Option<String>> {
    let handle = app.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(handle.state::<SignNotify>().take_pending());
    })
    .map_err(|e| AppError::Platform(format!("通知跳转回调失败: {e}")))?;
    rx.recv()
        .map_err(|e| AppError::Platform(format!("通知跳转结果读取失败: {e}")))?
}
