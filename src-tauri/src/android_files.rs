//! 安卓文件桥：系统文件选择器与保存到公共下载目录（Kotlin FileBridgePlugin）。
//!
//! Kotlin 侧是 `com.qingqian.app.FileBridgePlugin`：pickFiles 调系统选择器并
//! 把选中文件复制到应用缓存，saveToDownloads 把缓存里的临时文件写入公共
//! 「下载/青签」（Android 10+ 走 MediaStore）。非安卓平台为空实现
//! （平台差异，不是功能降级）。

#[cfg(not(target_os = "android"))]
use crate::error::Result;

/// 安卓端选中的文件（Kotlin 已复制到应用缓存，路径可直接给 Rust 读）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PickedFile {
    pub name: String,
    pub path: String,
    pub size: u64,
}

#[cfg(target_os = "android")]
mod imp {
    use crate::error::{AppError, Result};
    use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
    use tauri::{AppHandle, Manager, Runtime, Wry};

    /// Kotlin 的 invoke.resolve 只能回 JSObject，所以 pickFiles 的数组
    /// 被包在 `{ files: [...] }` 里，这里按同样形状反序列化。
    #[derive(serde::Deserialize)]
    struct PickFilesResult {
        files: Vec<super::PickedFile>,
    }

    /// 文件落盘发生在后台任务里（拿不到 AppHandle），这里存一份全局句柄
    static APP: std::sync::OnceLock<AppHandle> = std::sync::OnceLock::new();

    /// 持有 Kotlin 插件句柄，供命令层调用
    pub struct AndroidFiles<R: Runtime>(PluginHandle<R>);

    impl<R: Runtime> AndroidFiles<R> {
        /// 把已下载到缓存的临时文件写入公共「下载/青签」，返回展示路径
        pub fn save_to_downloads(&self, path: &std::path::Path, name: &str) -> Result<String> {
            let value = self
                .0
                .run_mobile_plugin::<serde_json::Value>(
                    "saveToDownloads",
                    serde_json::json!({
                        "path": path.to_string_lossy(),
                        "name": name,
                    }),
                )
                .map_err(|e| AppError::Session(format!("保存到下载目录失败: {e}")))?;
            Ok(value
                .get("dir")
                .and_then(|v| v.as_str())
                .unwrap_or("下载/青签")
                .to_string())
        }

        /// 调系统文件选择器，Kotlin 已把文件复制到缓存目录
        pub fn pick_files(&self) -> Result<Vec<super::PickedFile>> {
            let result = self
                .0
                .run_mobile_plugin::<PickFilesResult>("pickFiles", serde_json::json!({}))
                .map_err(|e| AppError::Session(format!("选择文件失败: {e}")))?;
            Ok(result.files)
        }
    }

    pub fn init() -> TauriPlugin<Wry> {
        Builder::new("file-bridge")
            .setup(|app, api| {
                let handle = api
                    .register_android_plugin("com.qingqian.app", "FileBridgePlugin")
                    .map_err(|e| e.to_string())?;
                app.manage(AndroidFiles(handle));
                let _ = APP.set(app.clone());
                Ok(())
            })
            .build()
    }

    pub fn save_to_downloads(path: &std::path::Path, name: &str) -> Result<String> {
        with_plugin(|p| p.save_to_downloads(path, name))
    }

    pub fn pick_files() -> Result<Vec<super::PickedFile>> {
        with_plugin(|p| p.pick_files())
    }

    /// 统一从全局 AppHandle 取插件实例：后台任务（文件落盘）拿不到 AppHandle，
    /// 命令层也没必要额外传参。
    fn with_plugin<R>(f: impl FnOnce(&AndroidFiles<Wry>) -> Result<R>) -> Result<R> {
        let app = APP
            .get()
            .ok_or_else(|| AppError::Session("文件桥插件尚未注册".into()))?;
        let state = app
            .try_state::<AndroidFiles<Wry>>()
            .ok_or_else(|| AppError::Session("文件桥插件尚未注册".into()))?;
        f(state.inner())
    }
}

#[cfg(target_os = "android")]
pub use imp::{init, pick_files, save_to_downloads};

#[cfg(not(target_os = "android"))]
pub fn init() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    // 桌面端没有这层桥，注册空插件只为让 lib.rs 的插件列表保持平台无关
    tauri::plugin::Builder::new("file-bridge").build()
}

#[cfg(not(target_os = "android"))]
pub fn save_to_downloads(_path: &std::path::Path, _name: &str) -> Result<String> {
    Err(crate::error::AppError::Platform(
        "保存到下载目录仅在安卓端可用".into(),
    ))
}

#[cfg(not(target_os = "android"))]
pub fn pick_files() -> Result<Vec<PickedFile>> {
    Ok(Vec::new())
}
