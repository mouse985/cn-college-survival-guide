//! 服务端下发的参数包：落盘缓存与读取。
//!
//! 参数包由 `/api/qingqian/v2/capability` 下发，按设备会话密钥加密。
//! 解出后写入 `data/params.bin`（经 `secret::seal_with` 加密），
//! 供 agent 在生成提示词时读取。
//!
//! 参数包过期为 1 小时；过期或缺失时读取报错，任务侧据此提示重新获取。

#![cfg_attr(not(target_os = "android"), allow(dead_code))]

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::error::{AppError, Result};

const CACHE_AAD: &[u8] = b"params.v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedParams {
    pub version: u32,
    pub expires_at: i64,
    pub document: String,
}

static DIR: OnceLock<PathBuf> = OnceLock::new();
static CURRENT: OnceLock<Mutex<Option<CachedParams>>> = OnceLock::new();

fn slot() -> &'static Mutex<Option<CachedParams>> {
    CURRENT.get_or_init(|| Mutex::new(None))
}

fn cache_path() -> Result<PathBuf> {
    DIR.get()
        .map(|dir| dir.join("params.bin"))
        .ok_or_else(|| AppError::Store("参数包目录未初始化".into()))
}

/// 初始化缓存目录（主进程与 `:core` 都需要调用一次）
pub fn init(data_dir: &Path) {
    let _ = DIR.set(data_dir.to_path_buf());
}

pub fn save(params: &CachedParams) -> Result<()> {
    let path = cache_path()?;
    let text = serde_json::to_vec(params)
        .map_err(|e| AppError::Store(format!("序列化参数包失败: {e}")))?;
    crate::secret::seal_with(&path, &text, Some(CACHE_AAD))?;
    if let Ok(mut guard) = slot().lock() {
        *guard = Some(params.clone());
    }
    Ok(())
}

fn read_disk() -> Result<Option<CachedParams>> {
    let path = cache_path()?;
    let Some(raw) = crate::secret::open_with(&path, Some(CACHE_AAD))? else {
        return Ok(None);
    };
    serde_json::from_slice::<CachedParams>(&raw)
        .map(Some)
        .map_err(|e| AppError::Store(format!("解析参数包失败: {e}")))
}

/// 取技能卡全文。过期或缺失时报错，不回落内置文案。
pub fn document() -> Result<String> {
    let now = crate::store::now_unix();

    if let Ok(guard) = slot().lock() {
        if let Some(cached) = guard.as_ref() {
            if cached.expires_at > now && !cached.document.is_empty() {
                return Ok(cached.document.clone());
            }
        }
    }

    let Some(cached) = read_disk()? else {
        return Err(AppError::Api("参数包未就绪，请联网后重试".into()));
    };
    if cached.expires_at <= now || cached.document.is_empty() {
        return Err(AppError::Api("参数包已过期，请联网后重试".into()));
    }

    let document = cached.document.clone();
    if let Ok(mut guard) = slot().lock() {
        *guard = Some(cached);
    }
    Ok(document)
}

#[cfg(test)]
pub fn set_for_test(document: &str) {
    if let Ok(mut guard) = slot().lock() {
        *guard = Some(CachedParams {
            version: 1,
            expires_at: i64::MAX,
            document: document.to_string(),
        });
    }
}

#[derive(Deserialize)]
struct WireSections {
    skills: WireSkill,
}

#[derive(Deserialize)]
struct WireSkill {
    #[serde(default)]
    document: String,
}

#[derive(Deserialize)]
struct WireBundle {
    version: u32,
    sections: WireSections,
}

/// 解密服务端下发的参数包，返回（版本号, 技能卡全文）。
///
/// 有效期在响应外层，不参与加密内容。
///
/// 密钥：`SHA256(material || "capability|v1|" + generation)`，与 `ParamsService.js` 一致。
pub fn decrypt(
    material: &[u8],
    generation: u32,
    iv_b64: &str,
    tag_b64: &str,
    payload_b64: &str,
) -> Result<(u32, String)> {
    use aes_gcm::aead::{Aead, KeyInit};
    use aes_gcm::{Aes256Gcm, Nonce};
    use base64::Engine;
    use sha2::{Digest, Sha256};

    let engine = base64::engine::general_purpose::STANDARD;

    let mut hasher = Sha256::new();
    hasher.update(material);
    hasher.update(format!("capability|v1|{generation}").as_bytes());
    let key = hasher.finalize();

    let iv = engine
        .decode(iv_b64)
        .map_err(|e| AppError::Api(format!("参数包 iv 格式错误: {e}")))?;
    let tag = engine
        .decode(tag_b64)
        .map_err(|e| AppError::Api(format!("参数包 tag 格式错误: {e}")))?;
    let mut payload = engine
        .decode(payload_b64)
        .map_err(|e| AppError::Api(format!("参数包内容格式错误: {e}")))?;
    payload.extend_from_slice(&tag);

    if iv.len() != 12 {
        return Err(AppError::Api("参数包 iv 长度异常".into()));
    }

    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|e| AppError::Api(format!("初始化参数包解密失败: {e}")))?;
    let plain = cipher
        .decrypt(Nonce::from_slice(&iv), payload.as_ref())
        .map_err(|_| AppError::Api("参数包解密失败".into()))?;

    let bundle: WireBundle = serde_json::from_slice(&plain)
        .map_err(|e| AppError::Api(format!("参数包解析失败: {e}")))?;

    Ok((bundle.version, bundle.sections.skills.document))
}
