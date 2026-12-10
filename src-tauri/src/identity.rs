//! 客户端身份标识：device_id、build_id、版本号。
//!
//! - `x-device-id`：Android 上由系统 SSAID 派生，卸载重装不换号；
//!   桌面端首次启动生成随机值并落盘（见下方「为什么桌面端不加密这台份文件」）。
//! - `x-build-id`：构建时注入（见 `build.rs`），用于批次定位。
//! - `x-client-version`：包版本。
//! - `x-client-code`：固定 `qingqian`。
//!
//! 身份标识只用于区分"哪台设备、哪个批次"，不参与任何加解密运算。
//!
//! 为什么桌面端不加密这台份文件：device_id 本身不是秘密（它随每个请求发在请求头里），
//! 真正需要保护的是设备私钥与会话 material，那些走 `secret`（桌面端 DPAPI）。
//! 把 device_id 留在明文里，升级后不会因为换加密方式而变成"新设备"白占一个绑定名额。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tauri::Manager;

use crate::diag_codes::{self, Event};
use crate::error::{AppError, Result};

const DEVICE_ID_BYTES: usize = 32;

const BUILD_ID: &str = env!("QINGQIAN_BUILD_ID");

#[derive(Debug, Clone)]
pub struct Identity {
    pub device_id: String,
    pub build_id: &'static str,
    pub version: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredIdentity {
    device_id: String,
}

static IDENTITY: OnceLock<Identity> = OnceLock::new();

fn hex_of(bytes: &[u8]) -> String {
    const TABLE: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(TABLE[(byte >> 4) as usize] as char);
        out.push(TABLE[(byte & 0x0f) as usize] as char);
    }
    out
}

fn is_valid_device_id(value: &str) -> bool {
    value.len() == DEVICE_ID_BYTES * 2 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(target_os = "android")]
fn read_device_id(path: &Path) -> Option<String> {
    match crate::secret::open(path) {
        Ok(Some(bytes)) => match serde_json::from_slice::<StoredIdentity>(&bytes) {
            Ok(stored) if is_valid_device_id(&stored.device_id) => Some(stored.device_id),
            Ok(_) => {
                diag_codes::emit(Event::IdentityCorrupted, None);
                None
            }
            Err(_) => {
                diag_codes::emit(Event::IdentityCorrupted, None);
                None
            }
        },
        Ok(None) => None,
        Err(_) => {
            diag_codes::emit(Event::IdentityCorrupted, None);
            None
        }
    }
}

/// 桌面端：device_id 不是秘密，直接用明文 JSON，避免换加密方式后变成"新设备"
#[cfg(not(target_os = "android"))]
fn read_device_id(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    match serde_json::from_slice::<StoredIdentity>(&bytes) {
        Ok(stored) if is_valid_device_id(&stored.device_id) => Some(stored.device_id),
        Ok(_) => {
            diag_codes::emit(Event::IdentityCorrupted, None);
            None
        }
        Err(_) => {
            diag_codes::emit(Event::IdentityCorrupted, None);
            None
        }
    }
}

#[cfg(target_os = "android")]
fn store_device_id(path: &Path, device_id: &str) -> Result<()> {
    let text = serde_json::to_vec(&StoredIdentity {
        device_id: device_id.to_string(),
    })
    .map_err(|e| AppError::Store(format!("序列化 device_id 失败: {e}")))?;
    crate::secret::seal(path, &text)
}

#[cfg(not(target_os = "android"))]
fn store_device_id(path: &Path, device_id: &str) -> Result<()> {
    let text = serde_json::to_vec(&StoredIdentity {
        device_id: device_id.to_string(),
    })
    .map_err(|e| AppError::Store(format!("序列化 device_id 失败: {e}")))?;
    std::fs::write(path, text)
        .map_err(|e| AppError::Store(format!("写入 {} 失败: {e}", path.display())))
}

#[cfg(not(target_os = "android"))]
fn load_or_create(app: &tauri::AppHandle, path: &Path) -> Result<String> {
    let _ = app;
    if let Some(value) = read_device_id(path) {
        return Ok(value);
    }
    let mut raw = [0u8; DEVICE_ID_BYTES];
    getrandom::getrandom(&mut raw)
        .map_err(|e| AppError::Store(format!("生成 device_id 失败: {e}")))?;
    let device_id = hex_of(&raw);
    store_device_id(path, &device_id)?;
    Ok(device_id)
}

/// Android：`device_id = SHA256("qingqian.device.v1|" + ANDROID_ID)`。
///
/// SSAID 的作用域是「设备 + 应用签名 + 用户」，因此卸载重装保持不变，
/// 换设备、换签名、恢复出厂才会变化。
#[cfg(target_os = "android")]
fn load_or_create(app: &tauri::AppHandle, path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};

    let android_id = crate::attest::android_id(app)?;
    let mut hasher = Sha256::new();
    hasher.update(b"qingqian.device.v1|");
    hasher.update(android_id.as_bytes());
    let device_id = hex_of(&hasher.finalize());

    match read_device_id(path) {
        Some(stored) if stored == device_id => {}
        Some(_) => {
            diag_codes::emit(Event::IdentityRotated, None);
            store_device_id(path, &device_id)?;
        }
        None => store_device_id(path, &device_id)?,
    }

    Ok(device_id)
}

fn data_dir(app: &tauri::AppHandle) -> Result<PathBuf> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Store(format!("取应用数据目录失败: {e}")))?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| AppError::Store(format!("创建 {} 失败: {e}", dir.display())))?;
    Ok(dir)
}

/// 初始化身份（幂等）。必须在 `secret::install_from_android` 之后调用。
pub fn init(app: &tauri::AppHandle) -> Result<()> {
    if IDENTITY.get().is_some() {
        return Ok(());
    }

    let path = data_dir(app)?.join("identity.json");
    let device_id = load_or_create(app, &path)?;

    let identity = Identity {
        device_id,
        build_id: BUILD_ID,
        version: app.package_info().version.to_string(),
    };

    let _ = IDENTITY.set(identity);
    Ok(())
}

pub fn get() -> Result<&'static Identity> {
    IDENTITY
        .get()
        .ok_or_else(|| AppError::Store("客户端身份未初始化".into()))
}

/// 给发往服务端的请求注入身份头
pub fn apply(request: reqwest::RequestBuilder) -> Result<reqwest::RequestBuilder> {
    let identity = get()?;
    Ok(request
        .header("x-client-code", "qingqian")
        .header("x-client-version", &identity.version)
        .header("x-device-id", &identity.device_id)
        .header("x-build-id", identity.build_id))
}
