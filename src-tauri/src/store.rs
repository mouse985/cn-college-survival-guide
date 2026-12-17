//! 平台账号库：每个平台账号一个加密文件，落在当前青签账号的目录下
//!
//! ## 文件形状
//!
//! ```text
//! accounts/<青签账号>/platforms/<平台>/<账号>/store.json
//! 内容：{ "accounts": [ { platform, uid, fid, name, cookies, saved_at } ] }
//! ```
//!
//! 三层树：青签账号 → 平台 → 平台账号。平台账号节点就是凭据的唯一来源，
//! 一个文件只装一个账号：删除账号 = 删掉那个目录，不会像以前那样
//! 「从大数组里挑一项删掉、其余照旧」。
//!
//! ## 为什么对外接口还是 load / save 一对
//!
//! 调用方（账号列表、签到、监控、:core 队列）需要的是「这次操作涉及哪些账号」，
//! 不是「文件在哪」。目录拆分属于存储细节，留在这里；上层只看到一个账号数组。
//!
//! 只存 Cookie，不存手机号和密码——密码只在登录那一刻进内存。

use crate::error::{AppError, Result};
use crate::models::{Platform, StoredAccount};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Default)]
pub struct StoreData {
    pub accounts: Vec<StoredAccount>,
}

pub struct AccountStore;

impl AccountStore {
    pub fn new() -> Self {
        Self
    }

    /// 汇总当前青签账号名下的全部平台账号。
    ///
    /// 未登录青签时返回空表：账号数据只属于青签账号，没有青签账号就没有账号数据。
    pub fn load(&self) -> Result<StoreData> {
        let Some(qingqian) = crate::paths::current_account_opt()? else {
            return Ok(StoreData::default());
        };
        let platforms = crate::paths::account(qingqian)?.join("platforms");
        let mut accounts = Vec::new();
        let Ok(platform_dirs) = std::fs::read_dir(&platforms) else {
            // 目录还不存在 = 一个账号都没加过
            return Ok(StoreData::default());
        };
        // 三层树：platforms/<平台>/<账号>/store.json
        for platform_dir in platform_dirs.flatten() {
            let platform_path = platform_dir.path();
            if !platform_path.is_dir() {
                continue;
            }
            let Ok(account_dirs) = std::fs::read_dir(&platform_path) else {
                continue;
            };
            for account_dir in account_dirs.flatten() {
                let path = account_dir.path().join("store.json");
                if !path.is_file() {
                    continue;
                }
                let Some(bytes) = crate::secret::open(&path)? else {
                    // 认不出来的文件不猜内容，如实报错让用户重新添加该账号
                    return Err(AppError::Store(format!(
                        "平台账号文件无法解密：{}",
                        path.display()
                    )));
                };
                let file: StoreData = serde_json::from_slice(&bytes)
                    .map_err(|e| AppError::Store(format!("解析 {} 失败: {e}", path.display())))?;
                accounts.extend(file.accounts);
            }
        }
        Ok(StoreData { accounts })
    }

    /// 覆写当前青签账号名下的平台账号。
    ///
    /// 每个账号写自己那份文件；已经不在列表里的账号目录整个删掉。
    pub fn save(&self, data: &StoreData) -> Result<()> {
        let qingqian = crate::paths::current_account()?;
        let platforms = crate::paths::account(qingqian)?.join("platforms");
        std::fs::create_dir_all(&platforms)
            .map_err(|e| AppError::Store(format!("创建 {} 失败: {e}", platforms.display())))?;

        let mut keep: Vec<PathBuf> = Vec::with_capacity(data.accounts.len());
        for account in &data.accounts {
            let dir = crate::paths::platform_dir(qingqian, account.platform, &account.uid)?;
            let file = StoreData {
                accounts: vec![account.clone()],
            };
            let text = serde_json::to_string_pretty(&file)
                .map_err(|e| AppError::Store(format!("序列化账号库失败: {e}")))?;
            crate::secret::seal(&dir.join("store.json"), text.as_bytes())?;
            keep.push(dir);
        }

        // 清理已删除的账号：沿 platforms/<平台>/<账号>/ 两层走，删掉不在列表里的
        if let Ok(platform_dirs) = std::fs::read_dir(&platforms) {
            for platform_dir in platform_dirs.flatten() {
                let platform_path = platform_dir.path();
                if !platform_path.is_dir() {
                    continue;
                }
                if let Ok(account_dirs) = std::fs::read_dir(&platform_path) {
                    for account_dir in account_dirs.flatten() {
                        let dir = account_dir.path();
                        if keep.contains(&dir) {
                            continue;
                        }
                        if let Err(e) = std::fs::remove_dir_all(&dir) {
                            crate::diag::log(
                                "store",
                                &format!("清理已删除账号目录失败（{e}）：{}", dir.display()),
                            );
                        }
                    }
                }
                // 平台目录空了就删掉，不留空壳
                if std::fs::read_dir(&platform_path)
                    .map(|mut it| it.next().is_none())
                    .unwrap_or(false)
                {
                    let _ = std::fs::remove_dir(&platform_path);
                }
            }
        }
        Ok(())
    }

    /// 更新某个平台账号的整套凭据（cookie + 页面 localStorage），其余字段不动。
    ///
    /// 平台账号节点是凭据的唯一来源：任何窗口需要登录态都读这里，
    /// 登录/重新登录成功后也写回这里。local_storage 为空时保留原值。
    pub fn update_credentials(
        &self,
        platform: Platform,
        uid: &str,
        cookies: BTreeMap<String, String>,
        local_storage: BTreeMap<String, String>,
    ) -> Result<()> {
        let mut data = self.load()?;
        let Some(acc) = data
            .accounts
            .iter_mut()
            .find(|a| a.platform == platform && a.uid == uid)
        else {
            return Err(AppError::Store(format!("账号 {uid} 不在本地账号库中")));
        };
        acc.cookies = cookies;
        if !local_storage.is_empty() {
            acc.local_storage = local_storage;
        }
        acc.saved_at = now_unix();
        self.save(&data)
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
