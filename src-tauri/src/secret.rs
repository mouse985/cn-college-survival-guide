//! 本地凭证加密层（Android 用 Keystore，Windows 用 DPAPI）
//!
//! ## 密钥从哪来
//!
//! Android 侧由 `SecretBox.kt` 用 AndroidKeyStore 生成一枚不可导出的 AES 主密钥，
//! 用它包裹一个 32 字节随机 DEK；DEK 只在两个进程的内存里出现：
//!
//! - 主进程：`lib.rs` 的 setup 通过 `SecretPlugin` 取回；
//! - `:core`：`CoreBridge.start(context)` 解包后作为 JNI 参数传进来。
//!
//! Keystore 的私钥不可导出，所以即使拿到加密文件与 `.so`，也无法在应用进程之外解密。
//! 这不是「绝对安全」——root 用户可以注入应用进程——但把明文文件这条最省事的路堵死了。
//!
//! ## 文件格式
//!
//! ```text
//! +------+-------------+------------------+
//! | QQS1 | nonce (12B) | AES-256-GCM 密文 |
//! +------+-------------+------------------+
//! ```
//!
//! AAD 使用文件名：`store.json` 的密文不能被改名成 `auth.json` 后照样解开，
//! 避免攻击者用一个已知文件替换另一个。
//!
//! ## 认不出来的文件
//!
//! `open` 遇到没有 `QQS1`/`QQD1` 头的文件返回 `Ok(None)`。调用方一律当作
//! 「文件不存在」处理——不按明文猜内容，也不悄悄改写它。旧布局的文件在
//! 升级后首次启动时已被 `paths::purge_legacy` 清掉。
//!
//! ## 桌面端
//!
//! 桌面端没有 Keystore，用 Windows DPAPI（`CryptProtectData`）替代：
//! 密文绑定「当前用户 + 本机」，把数据目录整体拷到另一台机器后解不开。
//!
//! 文件格式与安卓一致，只是头换成 `QQD1`：
//!
//! ```text
//! +------+----------------------------------+
//! | QQD1 | DPAPI 密文（含文件名派生的 entropy）|
//! +------+----------------------------------+
//! ```
//!
//! 旧版本在桌面端写的是明文，`open` 认不出 `QQD1` 头会返回 `Ok(None)`，
//! 调用方按"文件不存在"处理（重新登录 / 重新绑定），不会把明文当成密文解错。
//!
//! 非 Windows 的桌面平台直接报错，不做明文直通——静默明文等于这层加密不存在。

use std::path::Path;
use std::sync::OnceLock;

use crate::error::{AppError, Result};

#[cfg(target_os = "android")]
use aes_gcm::aead::{Aead, KeyInit, Payload};
#[cfg(target_os = "android")]
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;

/// 加密文件头（仅 Android 使用）
#[cfg(target_os = "android")]
const MAGIC: &[u8; 4] = b"QQS1";
/// GCM nonce 长度（仅 Android 使用）
#[cfg(target_os = "android")]
const NONCE_LEN: usize = 12;

/// 桌面端密文头（DPAPI）
#[cfg(windows)]
const MAGIC_DESKTOP: &[u8; 4] = b"QQD1";

/// DPAPI 的附加熵：把「用途 + 文件名」混进去，
/// 让一份密文被改名顶替另一份文件时直接解不开。
#[cfg(windows)]
const DPAPI_ENTROPY_PREFIX: &[u8] = b"qingqian.local.v1|";

#[cfg(windows)]
mod dpapi {
    use super::DPAPI_ENTROPY_PREFIX;
    use crate::error::{AppError, Result};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    fn entropy_for(aad: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(DPAPI_ENTROPY_PREFIX.len() + aad.len());
        out.extend_from_slice(DPAPI_ENTROPY_PREFIX);
        out.extend_from_slice(aad);
        out
    }

    pub fn protect(plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        let entropy = entropy_for(aad);
        let input = CRYPT_INTEGER_BLOB {
            cbData: plaintext.len() as u32,
            pbData: plaintext.as_ptr() as *mut u8,
        };
        let entropy_blob = CRYPT_INTEGER_BLOB {
            cbData: entropy.len() as u32,
            pbData: entropy.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();

        unsafe {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                Some(&entropy_blob),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .map_err(|e| AppError::Store(format!("本地加密失败: {e}")))?;
        }

        let bytes = unsafe {
            std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec()
        };
        unsafe {
            let _ = LocalFree(Some(HLOCAL(output.pbData as *mut core::ffi::c_void)));
        }
        Ok(bytes)
    }

    pub fn unprotect(ciphertext: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        let entropy = entropy_for(aad);
        let input = CRYPT_INTEGER_BLOB {
            cbData: ciphertext.len() as u32,
            pbData: ciphertext.as_ptr() as *mut u8,
        };
        let entropy_blob = CRYPT_INTEGER_BLOB {
            cbData: entropy.len() as u32,
            pbData: entropy.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();

        unsafe {
            CryptUnprotectData(
                &input,
                None,
                Some(&entropy_blob),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .map_err(|e| {
                AppError::Store(format!(
                    "本地解密失败：文件损坏、被篡改，或不是本机（当前用户）写入的（{e}）"
                ))
            })?;
        }

        let bytes = unsafe {
            std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec()
        };
        unsafe {
            let _ = LocalFree(Some(HLOCAL(output.pbData as *mut core::ffi::c_void)));
        }
        Ok(bytes)
    }
}

static DEK: OnceLock<[u8; 32]> = OnceLock::new();

/// 安装数据密钥（base64）。重复安装必须是同一个值。
pub fn install(dek_base64: &str) -> Result<()> {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(dek_base64.trim())
        .map_err(|e| AppError::Store(format!("本地密钥格式错误: {e}")))?;
    let key: [u8; 32] = raw.try_into().map_err(|v: Vec<u8>| {
        AppError::Store(format!("本地密钥长度必须是 32 字节，收到 {}", v.len()))
    })?;

    if DEK.set(key).is_err() {
        // 已安装：两个进程/两次启动必须拿到同一把钥匙，否则会互相写坏数据
        let current = DEK.get().expect("DEK 已设置");
        if current != &key {
            return Err(AppError::Store("本地密钥不一致，拒绝继续读写凭证".into()));
        }
    }
    Ok(())
}

/// 取当前数据密钥；未安装时明确报错，不回落明文
#[cfg(target_os = "android")]
pub fn dek() -> Result<[u8; 32]> {
    DEK.get()
        .copied()
        .ok_or_else(|| AppError::Store("本地密钥未初始化".into()))
}

/// 加密并原子写入文件
pub fn seal(path: &Path, plaintext: &[u8]) -> Result<()> {
    seal_with(path, plaintext, None)
}

/// 加密并原子写入文件，AAD 由调用方指定
///
/// `aad` 为 `None` 时使用文件名；传入额外上下文时，密文与该校验数据绑定。
pub fn seal_with(path: &Path, plaintext: &[u8], aad: Option<&[u8]>) -> Result<()> {
    #[cfg(windows)]
    {
        let aad = match aad {
            Some(value) => value.to_vec(),
            None => aad_for(path),
        };
        let body = dpapi::protect(plaintext, &aad)?;
        let mut out = Vec::with_capacity(MAGIC_DESKTOP.len() + body.len());
        out.extend_from_slice(MAGIC_DESKTOP);
        out.extend_from_slice(&body);
        return write_atomic(path, &out);
    }

    #[cfg(all(not(windows), not(target_os = "android")))]
    {
        let _ = (path, plaintext, aad);
        return Err(AppError::Store(
            "当前平台不支持本地凭证加密，已拒绝写入".into(),
        ));
    }

    #[cfg(target_os = "android")]
    {
        let key = dek()?;
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|e| AppError::Store(format!("初始化本地加密失败: {e}")))?;
        let mut nonce_bytes = [0u8; NONCE_LEN];
        getrandom::getrandom(&mut nonce_bytes)
            .map_err(|e| AppError::Store(format!("生成随机 nonce 失败: {e}")))?;
        let nonce = Nonce::from_slice(&nonce_bytes);
        let aad = match aad {
            Some(value) => value.to_vec(),
            None => aad_for(path),
        };
        let ciphertext = cipher
            .encrypt(
                nonce,
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .map_err(|e| AppError::Store(format!("加密 {} 失败: {e}", path.display())))?;

        let mut out = Vec::with_capacity(MAGIC.len() + NONCE_LEN + ciphertext.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        write_atomic(path, &out)
    }
}

/// 读取并解密文件
///
/// 返回 `Ok(None)` 表示文件不存在，或者文件是旧的明文格式（交给调用方迁移）。
pub fn open(path: &Path) -> Result<Option<Vec<u8>>> {
    open_with(path, None)
}

/// 读取并解密文件，AAD 由调用方指定（与 `seal_with` 成对使用）
pub fn open_with(path: &Path, aad: Option<&[u8]>) -> Result<Option<Vec<u8>>> {
    if !path.exists() {
        return Ok(None);
    }
    let raw = std::fs::read(path)
        .map_err(|e| AppError::Store(format!("读取 {} 失败: {e}", path.display())))?;

    #[cfg(windows)]
    {
        if raw.len() < MAGIC_DESKTOP.len() || &raw[..MAGIC_DESKTOP.len()] != MAGIC_DESKTOP {
            // 旧版本桌面端写的是明文；认不出来就当作没有，由调用方重建
            return Ok(None);
        }
        let aad = match aad {
            Some(value) => value.to_vec(),
            None => aad_for(path),
        };
        return Ok(Some(dpapi::unprotect(&raw[MAGIC_DESKTOP.len()..], &aad)?));
    }

    #[cfg(all(not(windows), not(target_os = "android")))]
    {
        let _ = (path, raw, aad);
        return Err(AppError::Store(
            "当前平台不支持本地凭证解密，已拒绝读取".into(),
        ));
    }

    #[cfg(target_os = "android")]
    {
        if raw.len() < MAGIC.len() + NONCE_LEN || &raw[..MAGIC.len()] != MAGIC {
            return Ok(None);
        }
        let key = dek()?;
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|e| AppError::Store(format!("初始化本地解密失败: {e}")))?;
        let nonce = Nonce::from_slice(&raw[MAGIC.len()..MAGIC.len() + NONCE_LEN]);
        let aad = match aad {
            Some(value) => value.to_vec(),
            None => aad_for(path),
        };
        let plain = cipher
            .decrypt(
                nonce,
                Payload {
                    msg: &raw[MAGIC.len() + NONCE_LEN..],
                    aad: &aad,
                },
            )
            .map_err(|_| {
                AppError::Store(format!(
                    "解密 {} 失败：文件损坏、被篡改，或不是本机的密钥",
                    path.display()
                ))
            })?;
        Ok(Some(plain))
    }
}

/// AAD：文件名（不含目录），防止把一份密文改名成另一份文件继续使用
#[cfg(any(target_os = "android", windows))]
fn aad_for(path: &Path) -> Vec<u8> {
    path.file_name()
        .map(|n| n.to_string_lossy().as_bytes().to_vec())
        .unwrap_or_default()
}

/// 先写临时文件再 rename：读者要么看到旧文件，要么看到完整的新文件
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("qqtmp");
    std::fs::write(&tmp, bytes)
        .map_err(|e| AppError::Store(format!("写入 {} 失败: {e}", tmp.display())))?;
    std::fs::rename(&tmp, path)
        .map_err(|e| AppError::Store(format!("替换 {} 失败: {e}", path.display())))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 主进程侧：通过 Tauri 插件从 Android Keystore 取 DEK
// ---------------------------------------------------------------------------

#[cfg(target_os = "android")]
pub struct SecretHandle(tauri::plugin::PluginHandle<tauri::Wry>);

#[cfg(target_os = "android")]
impl SecretHandle {
    fn dek(&self) -> Result<String> {
        let value = self
            .0
            .run_mobile_plugin::<serde_json::Value>("dek", serde_json::json!({}))
            .map_err(|e| AppError::Store(format!("读取本地密钥失败: {e}")))?;
        value
            .get("dek")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| AppError::Store("密钥插件没有回传 dek".into()))
    }
}

/// 注册插件（与 study-overlay / update 同一套注册方式）
pub fn init() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri::plugin::Builder::new("secret")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            {
                use tauri::Manager;
                let handle = api
                    .register_android_plugin("com.qingqian.app", "SecretPlugin")
                    .map_err(|e| e.to_string())?;
                app.manage(SecretHandle(handle));
            }
            #[cfg(not(target_os = "android"))]
            {
                let _ = (app, api);
            }
            Ok(())
        })
        .build()
}

/// 主进程启动时安装 DEK
///
/// 失败**不回落明文**：本地凭证无法解密时，宁可让 AI/账号功能报错，
/// 也不能悄悄写一份明文回去，那等于这层加密不存在。
#[cfg(target_os = "android")]
pub fn install_from_android(app: &tauri::AppHandle) -> Result<()> {
    use std::sync::mpsc;
    use std::time::Duration;
    use tauri::Manager;

    let handle = app.clone();
    let (tx, rx) = mpsc::channel();
    app.run_on_main_thread(move || {
        let result = match handle.try_state::<SecretHandle>() {
            Some(plugin) => plugin.dek(),
            None => Err(AppError::Store("本地密钥插件尚未注册".into())),
        };
        let _ = tx.send(result);
    })
    .map_err(|e| AppError::Store(format!("读取本地密钥失败: {e}")))?;

    let value = rx
        .recv_timeout(Duration::from_secs(3))
        .map_err(|e| AppError::Store(format!("本地密钥读取超时: {e}")))??;
    install(&value)
}

#[cfg(not(target_os = "android"))]
pub fn install_from_android(_app: &tauri::AppHandle) -> Result<()> {
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("qq-secret-{}-{}", std::process::id(), tag));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("store.json")
    }

    #[test]
    fn seal_writes_ciphertext_and_open_roundtrips() {
        let path = temp_path("roundtrip");
        let _ = std::fs::remove_file(&path);

        seal_with(&path, b"hello-desktop", None).unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert_eq!(
            &raw[..MAGIC_DESKTOP.len()],
            MAGIC_DESKTOP,
            "桌面端必须写成 DPAPI 密文，不能回落明文"
        );
        assert_ne!(&raw[MAGIC_DESKTOP.len()..], b"hello-desktop");

        let plain = open_with(&path, None).unwrap().expect("应能解出");
        assert_eq!(plain, b"hello-desktop");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn tampered_ciphertext_fails_loudly() {
        let path = temp_path("tamper");
        let _ = std::fs::remove_file(&path);

        seal_with(&path, b"payload", None).unwrap();
        let mut broken = std::fs::read(&path).unwrap();
        let last = broken.len() - 1;
        broken[last] ^= 0x01;
        std::fs::write(&path, &broken).unwrap();

        assert!(open_with(&path, None).is_err(), "改过的密文必须报错");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn legacy_plaintext_is_treated_as_absent() {
        let path = temp_path("legacy");
        std::fs::write(&path, br#"{"device_id":"x"}"#).unwrap();

        assert!(
            open_with(&path, None).unwrap().is_none(),
            "旧版明文文件必须当作不存在，由调用方重新生成"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn aad_mismatch_fails() {
        let path = temp_path("aad");
        let _ = std::fs::remove_file(&path);

        seal_with(&path, b"payload", Some(b"params.v1")).unwrap();
        assert!(open_with(&path, Some(b"other.v1")).is_err(), "AAD 不同必须解不开");
        assert_eq!(
            open_with(&path, Some(b"params.v1")).unwrap().unwrap(),
            b"payload"
        );
        let _ = std::fs::remove_file(&path);
    }
}
