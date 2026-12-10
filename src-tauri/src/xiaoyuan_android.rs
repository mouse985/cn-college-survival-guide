//! 安卓端「校园撰写」数据目录。
//!
//! 手写转换运行期只吃 bin 字库（synth.bin / synth2.bin / dirt.bin）。
//! 这些文件在 APK assets 里是一个 zip（Gradle 构建时生成），首次调用时由
//! Kotlin 解压到应用私有目录，Rust 只拿路径。strokes/、skeleton/、
//! ai-strokes.json 等明文数据库只用于离线生成 bin，不参与运行、不进包。
//! 桌面端的数据目录在 `cmd_xiaoyuan::data_dir` 里直接走 resources，不走这里。

#[cfg(target_os = "android")]
mod imp {
    use std::path::PathBuf;
    use std::sync::OnceLock;

    use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
    use tauri::{AppHandle, Manager, Runtime, Wry};

    use crate::error::{AppError, Result};

    static APP: OnceLock<AppHandle> = OnceLock::new();
    static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

    struct XiaoyuanAndroid<R: Runtime>(PluginHandle<R>);

    impl<R: Runtime> XiaoyuanAndroid<R> {
        fn extract_data(&self) -> Result<String> {
            let value = self
                .0
                .run_mobile_plugin::<serde_json::Value>(
                    "extractData",
                    serde_json::json!({}),
                )
                .map_err(|error| AppError::Api(format!("解压手写数据失败: {error}")))?;
            value
                .get("path")
                .and_then(|item| item.as_str())
                .map(str::to_owned)
                .ok_or_else(|| AppError::Api("解压手写数据没有返回路径".into()))
        }

        /// 锁横屏 / 交还系统自动旋转（校园撰写页是左右两栏布局）
        fn set_orientation(&self, orientation: &str) -> Result<()> {
            self.0
                .run_mobile_plugin::<serde_json::Value>(
                    "setOrientation",
                    serde_json::json!({ "orientation": orientation }),
                )
                .map(|_| ())
                .map_err(|error| AppError::Api(format!("切换窗口方向失败: {error}")))
        }
    }

    pub fn init() -> TauriPlugin<Wry> {
        Builder::new("xiaoyuan-android")
            .setup(|app, api| {
                let handle = api
                    .register_android_plugin("com.qingqian.app", "XiaoyuanPlugin")
                    .map_err(|error| error.to_string())?;
                app.manage(XiaoyuanAndroid(handle));
                let _ = APP.set(app.clone());
                Ok(())
            })
            .build()
    }

    pub fn data_dir() -> Result<PathBuf> {
        if let Some(dir) = DATA_DIR.get() {
            return Ok(dir.clone());
        }
        let app = APP
            .get()
            .ok_or_else(|| AppError::Api("手写数据插件尚未注册".into()))?;
        let state = app
            .try_state::<XiaoyuanAndroid<Wry>>()
            .ok_or_else(|| AppError::Api("手写数据插件尚未注册".into()))?;
        let path = state.inner().extract_data()?;
        let dir = PathBuf::from(path);
        let _ = DATA_DIR.set(dir.clone());
        Ok(dir)
    }

    /// 自由函数版本：`cmd_xiaoyuan` 只拿得到 AppHandle，不直接持有插件句柄。
    pub fn set_orientation(orientation: &str) -> Result<()> {
        let app = APP
            .get()
            .ok_or_else(|| AppError::Api("手写数据插件尚未注册".into()))?;
        let state = app
            .try_state::<XiaoyuanAndroid<Wry>>()
            .ok_or_else(|| AppError::Api("手写数据插件尚未注册".into()))?;
        state.inner().set_orientation(orientation)
    }
}

#[cfg(target_os = "android")]
pub use imp::{data_dir, init, set_orientation};

#[cfg(not(target_os = "android"))]
pub fn init() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri::plugin::Builder::new("xiaoyuan-android").build()
}

#[cfg(not(target_os = "android"))]
pub fn data_dir() -> crate::error::Result<std::path::PathBuf> {
    Err(crate::error::AppError::Platform(
        "手写数据目录仅在安卓端由插件提供".into(),
    ))
}

/// 桌面端方向由窗口自己管，安卓的方向命令在桌面端是空操作
#[cfg(not(target_os = "android"))]
pub fn set_orientation(_orientation: &str) -> crate::error::Result<()> {
    Ok(())
}
