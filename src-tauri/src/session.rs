//! 本地会话信封。
//!
//! ```text
//! plaintext = "QQE1"(4) | generation(4 BE) | key_id(8) | material(32) | tail(32) | cap_expires_at(8 BE)
//! 落盘：secret::seal_with 整体 AES-256-GCM 加密
//! AAD  ："qqs2" | device_id | build_id
//! ```
//!
//! 每次读取都会重新生成 `tail` 并重写文件，使文件字节不重复；
//! `tail` 不参与任何校验。
//!
//! 文件不存在或解析失败时返回 `None`，由调用方重新申请会话。

// 桌面端不参与该流程，模块仅在 Android 上被调用
#![cfg_attr(not(target_os = "android"), allow(dead_code))]

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use tauri::Manager;

use crate::error::{AppError, Result};
use crate::identity;
use crate::store::now_unix;

const MAGIC: &[u8; 4] = b"QQE1";
const KEY_ID_LEN: usize = 8;
const MATERIAL_LEN: usize = 32;
const TAIL_LEN: usize = 32;
const PLAIN_LEN: usize = 4 + 4 + KEY_ID_LEN + MATERIAL_LEN + TAIL_LEN + 8;

#[derive(Debug, Clone)]
pub struct SessionKeys {
    pub generation: u32,
    pub key_id: [u8; KEY_ID_LEN],
    pub material: [u8; MATERIAL_LEN],
    pub cap_expires_at: i64,
}

impl SessionKeys {
    pub fn expired(&self, now: i64) -> bool {
        self.cap_expires_at <= now
    }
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

fn path_of(app: &tauri::AppHandle) -> Result<PathBuf> {
    Ok(data_dir(app)?.join("session.bin"))
}

fn aad() -> Result<Vec<u8>> {
    let identity = identity::get()?;
    Ok(format!(
        "qqs2|{}|{}",
        identity.device_id, identity.build_id
    )
    .into_bytes())
}

fn parse(raw: &[u8]) -> Option<SessionKeys> {
    if raw.len() != PLAIN_LEN || &raw[..4] != MAGIC {
        return None;
    }
    let generation = u32::from_be_bytes(raw[4..8].try_into().ok()?);
    let mut key_id = [0u8; KEY_ID_LEN];
    key_id.copy_from_slice(&raw[8..8 + KEY_ID_LEN]);
    let mut material = [0u8; MATERIAL_LEN];
    material.copy_from_slice(&raw[8 + KEY_ID_LEN..8 + KEY_ID_LEN + MATERIAL_LEN]);
    let expires_at = i64::from_be_bytes(
        raw[8 + KEY_ID_LEN + MATERIAL_LEN + TAIL_LEN..PLAIN_LEN]
            .try_into()
            .ok()?,
    );
    Some(SessionKeys {
        generation,
        key_id,
        material,
        cap_expires_at: expires_at,
    })
}

fn encode(keys: &SessionKeys) -> Vec<u8> {
    let mut out = Vec::with_capacity(PLAIN_LEN);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&keys.generation.to_be_bytes());
    out.extend_from_slice(&keys.key_id);
    out.extend_from_slice(&keys.material);

    let mut tail = [0u8; TAIL_LEN];
    if getrandom::getrandom(&mut tail).is_err() {
        let now = now_unix().to_be_bytes();
        for (index, slot) in tail.iter_mut().enumerate() {
            *slot = now[index % now.len()];
        }
    }
    out.extend_from_slice(&tail);
    out.extend_from_slice(&keys.cap_expires_at.to_be_bytes());
    out
}

pub fn load(app: &tauri::AppHandle) -> Result<Option<SessionKeys>> {
    let path = path_of(app)?;
    let Some(raw) = crate::secret::open_with(&path, Some(&aad()?))? else {
        return Ok(None);
    };
    let Some(keys) = parse(&raw) else {
        return Ok(None);
    };
    save(app, &keys)?;
    Ok(Some(keys))
}

pub fn save(app: &tauri::AppHandle, keys: &SessionKeys) -> Result<()> {
    let path = path_of(app)?;
    crate::secret::seal_with(&path, &encode(keys), Some(&aad()?))
}

pub fn clear(app: &tauri::AppHandle) -> Result<()> {
    let path = path_of(app)?;
    if path.exists() {
        std::fs::remove_file(&path)
            .map_err(|e| AppError::Store(format!("删除 {} 失败: {e}", path.display())))?;
    }
    Ok(())
}

// cap_token 内存缓存：不落盘，过期后重新获取

static CAP_TOKEN: OnceLock<Mutex<Option<(String, i64)>>> = OnceLock::new();

fn cap_slot() -> &'static Mutex<Option<(String, i64)>> {
    CAP_TOKEN.get_or_init(|| Mutex::new(None))
}

pub fn cap_token(now: i64) -> Option<String> {
    let guard = cap_slot().lock().ok()?;
    match guard.as_ref() {
        Some((token, expires_at)) if *expires_at - now > 60 => Some(token.clone()),
        _ => None,
    }
}

pub fn set_cap_token(token: String, expires_at: i64) {
    if let Ok(mut guard) = cap_slot().lock() {
        *guard = Some((token, expires_at));
    }
}

/// 请求头 `x-client-key` 的值
pub fn client_key(keys: &SessionKeys) -> String {
    let mut raw = Vec::with_capacity(4 + 8 + MATERIAL_LEN + TAIL_LEN);
    raw.extend_from_slice(&keys.generation.to_be_bytes());
    raw.extend_from_slice(&keys.key_id);
    raw.extend_from_slice(&keys.material);

    let mut tail = [0u8; TAIL_LEN];
    if getrandom::getrandom(&mut tail).is_err() {
        let now = now_unix().to_be_bytes();
        for (index, slot) in tail.iter_mut().enumerate() {
            *slot = now[index % now.len()];
        }
    }
    raw.extend_from_slice(&tail);

    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(raw)
}
