//! 账号库：Cookie 落在应用私有目录，重启后无需重新登录
//!
//! 文件结构（store.json）：
//! { "accounts": [{ platform, uid, fid, name, cookies, saved_at }] }
//!
//! 只存 Cookie，不存手机号和密码——密码只在登录那一刻进内存。

use crate::error::{AppError, Result};
use crate::models::StoredAccount;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Default)]
pub struct StoreData {
    pub accounts: Vec<StoredAccount>,
}

pub struct AccountStore {
    path: PathBuf,
}

impl AccountStore {
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join("store.json"),
        }
    }

    pub fn load(&self) -> Result<StoreData> {
        // 加密文件：直接解密
        if let Some(bytes) = crate::secret::open(&self.path)? {
            return serde_json::from_slice(&bytes)
                .map_err(|e| AppError::Store(format!("解析 {} 失败: {e}", self.path.display())));
        }
        if !self.path.exists() {
            return Ok(StoreData::default());
        }
        // 旧明文：解析成功后再立即加密重写，不保留双份
        let text = std::fs::read_to_string(&self.path)
            .map_err(|e| AppError::Store(format!("读取 {} 失败: {e}", self.path.display())))?;
        let data: StoreData = serde_json::from_str(&text)
            .map_err(|e| AppError::Store(format!("解析 {} 失败: {e}", self.path.display())))?;
        crate::secret::seal(&self.path, text.as_bytes())?;
        Ok(data)
    }

    pub fn save(&self, data: &StoreData) -> Result<()> {
        let text = serde_json::to_string_pretty(data)
            .map_err(|e| AppError::Store(format!("序列化账号库失败: {e}")))?;
        crate::secret::seal(&self.path, text.as_bytes())
    }
}

/// 当前时间，unix 秒
pub fn now_unix() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
