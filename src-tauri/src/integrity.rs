//! 安装包完整性校验（Android）
//!
//! 由 Kotlin 的 `IntegrityPlugin` 读取 APK 签名证书 SHA-256，
//! 与正式证书指纹比对。失败时**不终止进程**，而是让所有核心功能在启动闸门处
//! 返回明确错误——用户还能打开界面、看到原因，也能自己判断是不是装错了渠道包。
//!
//! 桌面端没有安装包签名概念，直接放行。

#[cfg(target_os = "android")]
use crate::error::AppError;
use crate::error::Result;

#[cfg(target_os = "android")]
pub struct IntegrityHandle(tauri::plugin::PluginHandle<tauri::Wry>);

#[cfg(target_os = "android")]
impl IntegrityHandle {
    fn status(&self) -> Result<(bool, String)> {
        let value = self
            .0
            .run_mobile_plugin::<serde_json::Value>("status", serde_json::json!({}))
            .map_err(|e| AppError::Auth(format!("读取安装包签名失败: {e}")))?;
        let trusted = value
            .get("trusted")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let reason = value
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("未知原因")
            .to_string();
        Ok((trusted, reason))
    }
}

/// 注册插件（与 study-overlay / secret / update 同一套方式）
pub fn init() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri::plugin::Builder::new("integrity")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            {
                use tauri::Manager;
                let handle = api
                    .register_android_plugin("com.qingqian.app", "IntegrityPlugin")
                    .map_err(|e| e.to_string())?;
                app.manage(IntegrityHandle(handle));
            }
            #[cfg(not(target_os = "android"))]
            {
                let _ = (app, api);
            }
            Ok(())
        })
        .build()
}

/// 核心功能启动前的完整性检查
pub fn check(app: &tauri::AppHandle) -> Result<()> {
    #[cfg(target_os = "android")]
    {
        use std::sync::mpsc;
        use std::time::Duration;
        use tauri::Manager;

        let handle = app.clone();
        let (tx, rx) = mpsc::channel();
        app.run_on_main_thread(move || {
            let result = match handle.try_state::<IntegrityHandle>() {
                Some(plugin) => plugin.status(),
                None => Err(AppError::Auth("签名校验插件尚未注册".into())),
            };
            let _ = tx.send(result);
        })
        .map_err(|e| AppError::Auth(format!("签名校验调度失败: {e}")))?;

        let (trusted, reason) = rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|e| AppError::Auth(format!("签名校验超时: {e}")))??;
        if trusted {
            Ok(())
        } else {
            Err(AppError::Auth(format!(
                "安装包签名校验失败（{reason}），核心功能已锁定，请从官方渠道重新安装"
            )))
        }
    }

    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Ok(())
    }
}
