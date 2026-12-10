//! 设备密钥插件桥接。
//!
//! 通过 `AttestPlugin` 调用 AndroidKeyStore 中的 RSA-2048 密钥，提供：
//! 公钥导出、签名（SHA256withRSA）、解密（RSA-OAEP）。
//! 私钥由系统保管，不导出到应用进程。
//!
//! 桌面端没有对应实现，直接返回明确错误。

// 桌面端只有拒绝分支
#![cfg_attr(not(target_os = "android"), allow(dead_code))]

#[cfg(target_os = "android")]
use base64::Engine;
#[cfg(target_os = "android")]
use serde_json::{json, Value};
#[cfg(target_os = "android")]
use std::time::Duration;
#[cfg(target_os = "android")]
use tauri::Manager;

use crate::error::{AppError, Result};

#[cfg(target_os = "android")]
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

#[cfg(target_os = "android")]
pub struct AttestHandle(tauri::plugin::PluginHandle<tauri::Wry>);

pub fn init() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri::plugin::Builder::new("attest")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            {
                use tauri::Manager;
                let handle = api
                    .register_android_plugin("com.qingqian.app", "AttestPlugin")
                    .map_err(|e| e.to_string())?;
                app.manage(AttestHandle(handle));
            }
            #[cfg(not(target_os = "android"))]
            {
                let _ = (app, api);
            }
            Ok(())
        })
        .build()
}

#[cfg(target_os = "android")]
fn call(app: &tauri::AppHandle, command: &'static str, payload: Value) -> Result<Value> {
    use std::sync::mpsc;

    let handle = app.clone();
    let (tx, rx) = mpsc::channel();
    app.run_on_main_thread(move || {
        let result = match handle.try_state::<AttestHandle>() {
            Some(state) => state
                .0
                .run_mobile_plugin::<Value>(command, payload)
                .map_err(|e| AppError::Store(format!("设备密钥插件调用失败: {e}"))),
            None => Err(AppError::Store("设备密钥插件尚未注册".into())),
        };
        let _ = tx.send(result);
    })
    .map_err(|e| AppError::Store(format!("调度设备密钥调用失败: {e}")))?;

    rx.recv_timeout(CALL_TIMEOUT)
        .map_err(|e| AppError::Store(format!("设备密钥调用超时: {e}")))?
}

#[cfg(target_os = "android")]
fn field(value: &Value, key: &str) -> Result<String> {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| AppError::Store(format!("设备密钥插件没有回传 {key}")))
}

#[cfg(target_os = "android")]
pub fn public_key(app: &tauri::AppHandle) -> Result<String> {
    let value = call(app, "publicKey", json!({}))?;
    field(&value, "pubkey")
}

#[cfg(target_os = "android")]
pub fn android_id(app: &tauri::AppHandle) -> Result<String> {
    let value = call(app, "androidId", json!({}))?;
    field(&value, "androidId")
}

#[cfg(target_os = "android")]
pub fn sign(app: &tauri::AppHandle, data: &[u8]) -> Result<Vec<u8>> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(data);
    let value = call(app, "sign", json!({ "data": encoded }))?;
    let signature = field(&value, "signature")?;
    base64::engine::general_purpose::STANDARD
        .decode(signature)
        .map_err(|e| AppError::Store(format!("签名结果格式错误: {e}")))
}

#[cfg(target_os = "android")]
pub fn decrypt(app: &tauri::AppHandle, data: &[u8]) -> Result<Vec<u8>> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(data);
    let value = call(app, "decrypt", json!({ "data": encoded }))?;
    let plain = field(&value, "plain")?;
    base64::engine::general_purpose::STANDARD
        .decode(plain)
        .map_err(|e| AppError::Store(format!("解密结果格式错误: {e}")))
}

#[cfg(not(target_os = "android"))]
mod desktop {
    //! 桌面端的等价实现：Keystore 不可用，改成"软件 RSA + DPAPI 封私钥"。
    //!
    //! 私钥由 `secret::seal_with` 用 DPAPI 加密后落在应用数据目录，
    //! 绑定「当前用户 + 本机」：把整个数据目录拷到另一台电脑后解不开。
    //! 公开部分（公钥）与安卓完全一致：X.509 SubjectPublicKeyInfo DER 的 base64。

    use std::path::PathBuf;
    use std::sync::OnceLock;

    use base64::Engine;
    use rand_core::OsRng;
    use rsa::pkcs1::{DecodeRsaPrivateKey, EncodeRsaPrivateKey};
    use rsa::pkcs1v15::SigningKey;
    use rsa::pkcs8::EncodePublicKey;
    use rsa::signature::{SignatureEncoding, Signer};
    use rsa::{Oaep, RsaPrivateKey, RsaPublicKey};
    use sha1::Sha1;
    use sha2::Sha256;
    use tauri::Manager;

    use crate::error::{AppError, Result};

    const KEY_FILE: &str = "attest.key";
    const KEY_AAD: &[u8] = b"attest.key.v1";

    static KEY: OnceLock<RsaPrivateKey> = OnceLock::new();

    fn load(app: &tauri::AppHandle) -> Result<&'static RsaPrivateKey> {
        if let Some(key) = KEY.get() {
            return Ok(key);
        }

        let dir = app
            .path()
            .app_data_dir()
            .map_err(|e| AppError::Store(format!("取应用数据目录失败: {e}")))?;
        let path: PathBuf = dir.join(KEY_FILE);

        let private = match crate::secret::open_with(&path, Some(KEY_AAD))? {
            Some(raw) => RsaPrivateKey::from_pkcs1_der(&raw)
                .map_err(|e| AppError::Store(format!("设备私钥损坏: {e}")))?,
            None => {
                let mut rng = OsRng;
                let generated = RsaPrivateKey::new(&mut rng, 2048)
                    .map_err(|e| AppError::Store(format!("生成设备密钥失败: {e}")))?;
                let der = generated
                    .to_pkcs1_der()
                    .map_err(|e| AppError::Store(format!("编码设备私钥失败: {e}")))?;
                crate::secret::seal_with(&path, der.as_bytes(), Some(KEY_AAD))?;
                generated
            }
        };

        Ok(KEY.get_or_init(|| private))
    }

    pub fn public_key(app: &tauri::AppHandle) -> Result<String> {
        let public = RsaPublicKey::from(load(app)?);
        let der = public
            .to_public_key_der()
            .map_err(|e| AppError::Store(format!("编码设备公钥失败: {e}")))?;
        Ok(base64::engine::general_purpose::STANDARD.encode(der.as_bytes()))
    }

    /// 与服务端 `crypto.verify('RSA-SHA256', ...)` 对应：PKCS#1 v1.5 + SHA-256
    pub fn sign(app: &tauri::AppHandle, data: &[u8]) -> Result<Vec<u8>> {
        let signing = SigningKey::<Sha256>::new(load(app)?.clone());
        Ok(signing.sign(data).to_bytes().to_vec())
    }

    /// 与服务端 `publicEncrypt({ oaepHash: 'sha1' })` 对应：RSA-OAEP + MGF1-SHA1
    pub fn decrypt(app: &tauri::AppHandle, data: &[u8]) -> Result<Vec<u8>> {
        load(app)?
            .decrypt(Oaep::new::<Sha1>(), data)
            .map_err(|e| AppError::Store(format!("设备密钥解密失败: {e}")))
    }
}

#[cfg(not(target_os = "android"))]
pub fn public_key(app: &tauri::AppHandle) -> Result<String> {
    desktop::public_key(app)
}

#[cfg(not(target_os = "android"))]
pub fn android_id(_app: &tauri::AppHandle) -> Result<String> {
    Err(AppError::Store("设备标识仅 Android 支持".into()))
}

#[cfg(not(target_os = "android"))]
pub fn sign(app: &tauri::AppHandle, data: &[u8]) -> Result<Vec<u8>> {
    desktop::sign(app, data)
}

#[cfg(not(target_os = "android"))]
pub fn decrypt(app: &tauri::AppHandle, data: &[u8]) -> Result<Vec<u8>> {
    desktop::decrypt(app, data)
}

#[cfg(all(test, windows))]
mod desktop_parity_tests {
    //! 校验桌面端用的 RSA 参数与服务端完全一致：
    //! 签名 RSA-PKCS1v15-SHA256、解封 RSA-OAEP(MGF1-SHA1)、公钥 X.509 SPKI DER。

    use rand_core::OsRng;
    use rsa::pkcs1v15::{Signature, SigningKey, VerifyingKey};
    use rsa::pkcs8::{DecodePublicKey, EncodePublicKey};
    use rsa::signature::{SignatureEncoding, Signer, Verifier};
    use rsa::{Oaep, RsaPrivateKey, RsaPublicKey};
    use sha1::Sha1;
    use sha2::Sha256;

    #[test]
    fn public_key_der_survives_roundtrip_and_verifies_signature() {
        let key = RsaPrivateKey::new(&mut OsRng, 2048).expect("生成密钥");

        // 服务端拿到的是 base64(SPKI DER)，再包成 PEM 交给 crypto.verify
        let der = RsaPublicKey::from(&key)
            .to_public_key_der()
            .expect("导出 SPKI");
        let parsed = RsaPublicKey::from_public_key_der(der.as_bytes()).expect("解析 SPKI");

        let payload = b"nonce|device|build";
        let signature_bytes = SigningKey::<Sha256>::new(key.clone())
            .sign(payload)
            .to_bytes()
            .to_vec();

        let verifying = VerifyingKey::<Sha256>::new(parsed);
        let signature = Signature::try_from(signature_bytes.as_slice()).expect("签名长度");
        verifying.verify(payload, &signature).expect("验签通过");

        // 改一个字节必须验不过：确认走的是真签名，不是长度匹配
        let mut tampered = signature_bytes.clone();
        tampered[0] ^= 0x01;
        let bad = Signature::try_from(tampered.as_slice()).expect("签名长度");
        assert!(verifying.verify(payload, &bad).is_err());
    }

    #[test]
    fn oaep_sha1_matches_server_wrapping() {
        let key = RsaPrivateKey::new(&mut OsRng, 2048).expect("生成密钥");
        let material = [7u8; 32];

        // 服务端：publicEncrypt({ padding: OAEP, oaepHash: 'sha1' })
        let wrapped = RsaPublicKey::from(&key)
            .encrypt(&mut OsRng, Oaep::new::<Sha1>(), &material)
            .expect("封装 material");

        let plain = key
            .decrypt(Oaep::new::<Sha1>(), &wrapped)
            .expect("客户端解封");
        assert_eq!(plain, material);
    }
}
