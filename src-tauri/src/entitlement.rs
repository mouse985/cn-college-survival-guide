//! 功能权益：按「青签账号 + 功能点 + 时间段」控制核心功能能否启动。
//!
//! ## 为什么单独一层
//!
//! `user_auth::ensure_feature_access` 只回答「这枚会话还有效吗」，
//! 它挡不住「登录有效但没买这个功能」以及「买了但还没到开放时间」。
//! 两者是不同的失败语义，混在一个字符串里以后没法做「功能中心」和到期提醒，
//! 所以这里把功能点、授权与时间窗独立建模。
//!
//! ## 权益从哪来
//!
//! 落盘文件 `entitlements.json`（应用私有目录）：
//!
//! ```json
//! {
//!   "account_id": 123,
//!   "fetched_at": 1794000000,
//!   "grants": [
//!     { "key": "study", "enabled": true, "start_at": 1794000000, "end_at": 1796592000 },
//!     { "key": "campus_run", "enabled": true }
//!   ]
//! }
//! ```
//!
//! 当前阶段由运营/服务端下发这个文件；后续接入付费接口时，只需要在
//! `user_auth::ensure_feature_access` 里先拉远程权益再落盘，校验逻辑不用动。
//!
//! ## 默认策略
//!
//! **文件不存在 = 未获取到授权**，功能一律锁定。这一条与旧版本相反：
//! 旧版本把"没有文件"当成"尚未接入权益系统、全部放开"，等于任何人删掉这个文件
//! 就能解锁全部功能。现在文件只是服务端授权的本地缓存，
//! 判定必须以服务端返回的 `grants` 为准。
//!
//! ## 缓存有效期
//!
//! `fetched_at` 超过 24 小时即视为过期。服务端的权益可能被撤销或到期，
//! 一份永久有效的本地副本会把"已撤销"变成"仍可用"。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::error::{AppError, Result};
use crate::store::now_unix;

/// 本地授权缓存的最长有效期
pub const CACHE_MAX_AGE_SECS: i64 = 24 * 3600;

/// 可授权功能点
///
/// `key` 是对外契约（服务端按它下发、前端按它展示），上线后不能改名；
/// 需要新增功能时只在末尾追加。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
    /// 刷课（学习通视频任务点）
    Study,
    /// 刷题（学习通章节测验 / 课后作业）
    Answer,
    /// 校园跑
    CampusRun,
    /// 模拟定位（含教师位置同步与手动选点）
    MockLocation,
    /// 人才呀签到码
    RencaiyaSignCode,
    /// 人才呀作业 AI 答题
    RencaiyaHomework,
    /// 远程面试助手
    Interview,
    // 校园撰写（文档转手写稿）
    // XiaoyuanWrite,
}

impl Feature {
    /// 全部功能点，顺序即界面展示顺序
    pub const ALL: [Feature; 7] = [
        Feature::Study,
        Feature::Answer,
        Feature::CampusRun,
        Feature::MockLocation,
        Feature::RencaiyaSignCode,
        Feature::RencaiyaHomework,
        Feature::Interview,
        // Feature::XiaoyuanWrite,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Feature::Study => "study",
            Feature::Answer => "answer",
            Feature::CampusRun => "campus_run",
            Feature::MockLocation => "mock_location",
            Feature::RencaiyaSignCode => "rencaiya_sign_code",
            Feature::RencaiyaHomework => "rencaiya_homework",
            Feature::Interview => "interview",
            // Feature::XiaoyuanWrite => "xiaoyuan_write",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Feature::Study => "刷课",
            Feature::Answer => "刷题",
            Feature::CampusRun => "校园跑",
            Feature::MockLocation => "模拟定位",
            Feature::RencaiyaSignCode => "人才呀取码",
            Feature::RencaiyaHomework => "人才呀作业答题",
            Feature::Interview => "远程面试助手",
            // Feature::XiaoyuanWrite => "校园撰写",
        }
    }
}

/// 服务端下发的一条功能授权
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeatureGrant {
    /// 对应 [`Feature::key`]
    pub key: String,
    /// 是否启用；缺省视为启用
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// 开放起始时间（unix 秒）；缺省表示立即开放
    #[serde(default)]
    pub start_at: Option<i64>,
    /// 开放结束时间（unix 秒）；缺省表示长期有效
    #[serde(default)]
    pub end_at: Option<i64>,
    /// 运营备注（如套餐名），用于界面提示
    #[serde(default)]
    pub note: Option<String>,
}

fn default_enabled() -> bool {
    true
}

/// `entitlements.json` 的文件结构
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct EntitlementFile {
    /// 权益所属的青签用户 id：换账号后旧文件自然不匹配，防止串号
    #[serde(default)]
    account_id: Option<i64>,
    /// 下发时间（排查用，不参与判定）
    #[serde(default)]
    fetched_at: i64,
    #[serde(default)]
    grants: Vec<FeatureGrant>,
}

/// 前端「功能中心」用的展示结构
#[derive(Debug, Clone, Serialize)]
pub struct FeatureEntitlementView {
    pub key: String,
    pub label: String,
    /// 综合启用位与时间窗后的「当前是否可用」
    pub enabled: bool,
    pub start_at: Option<i64>,
    pub end_at: Option<i64>,
    pub note: Option<String>,
    /// 不可用原因（可用时为空串），直接展示给用户
    pub reason: String,
}

pub struct EntitlementStore {
    path: PathBuf,
}

impl EntitlementStore {
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join("entitlements.json"),
        }
    }

    /// 读权益文件；不存在返回 None（= 未接入权益系统）
    fn load(&self) -> Result<Option<EntitlementFile>> {
        if !self.path.exists() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(&self.path)
            .map_err(|e| AppError::Store(format!("读取 {} 失败: {e}", self.path.display())))?;
        let file = serde_json::from_str(&text)
            .map_err(|e| AppError::Store(format!("解析 {} 失败: {e}", self.path.display())))?;
        Ok(Some(file))
    }

    /// 写入服务端下发的授权（唯一合法来源）
    pub fn save(&self, account_id: i64, fetched_at: i64, grants: Vec<FeatureGrant>) -> Result<()> {
        let file = EntitlementFile {
            account_id: Some(account_id),
            fetched_at,
            grants,
        };
        let text = serde_json::to_string_pretty(&file)
            .map_err(|e| AppError::Store(format!("序列化权益失败: {e}")))?;
        std::fs::write(&self.path, text)
            .map_err(|e| AppError::Store(format!("写入 {} 失败: {e}", self.path.display())))
    }

    /// 校验某账号在某时刻能否启动某功能
    ///
    /// 失败原因的措辞是面向用户的：要么没取到授权，要么缓存过期，
    /// 要么没开通，要么还没到时间，要么已到期。
    pub fn check(&self, account_id: i64, feature: Feature, now: i64) -> Result<()> {
        let Some(file) = self.load()? else {
            return Err(AppError::Auth(format!(
                "{}：未获取到功能授权，请联网后重试",
                feature.label()
            )));
        };
        if file.account_id != Some(account_id) {
            return Err(AppError::Auth(format!(
                "{}：当前账号没有功能授权，请确认登录的是已开通套餐的账号",
                feature.label()
            )));
        }
        if file.fetched_at <= 0 || now.saturating_sub(file.fetched_at) > CACHE_MAX_AGE_SECS {
            return Err(AppError::Auth(format!(
                "{}：功能授权已过期，请联网后重试",
                feature.label()
            )));
        }
        let Some(grant) = file.grants.iter().find(|g| g.key == feature.key()) else {
            return Err(AppError::Auth(format!(
                "{}：当前账号未开通该功能",
                feature.label()
            )));
        };
        if !grant.enabled {
            return Err(AppError::Auth(format!(
                "{}：功能已被停用{}",
                feature.label(),
                grant
                    .note
                    .as_deref()
                    .map(|n| format!("（{n}）"))
                    .unwrap_or_default()
            )));
        }
        if let Some(start) = grant.start_at {
            if now < start {
                return Err(AppError::Auth(format!(
                    "{}：将于 {} 开放",
                    feature.label(),
                    fmt_ts(start)
                )));
            }
        }
        if let Some(end) = grant.end_at {
            if now > end {
                return Err(AppError::Auth(format!(
                    "{}：已于 {} 到期",
                    feature.label(),
                    fmt_ts(end)
                )));
            }
        }
        Ok(())
    }

    /// 全部功能点的当前状态（前端展示用，不做登录态校验）
    pub fn views(&self, account_id: i64, now: i64) -> Result<Vec<FeatureEntitlementView>> {
        let file = self.load()?;
        Ok(Feature::ALL
            .into_iter()
            .map(|feature| {
                let grant = file
                    .as_ref()
                    .filter(|f| f.account_id == Some(account_id))
                    .and_then(|f| f.grants.iter().find(|g| g.key == feature.key()));
                let (enabled, reason) = match grant {
                    // 没有这份授权记录：区分"从未取到"、"缓存过期"、"确实未开通"
                    None => match &file {
                        None => (false, "未获取到功能授权，请联网后重试".to_string()),
                        Some(f)
                            if f.fetched_at <= 0
                                || now.saturating_sub(f.fetched_at) > CACHE_MAX_AGE_SECS =>
                        {
                            (false, "功能授权已过期，请联网后重试".to_string())
                        }
                        Some(_) => (false, "当前账号未开通该功能".to_string()),
                    },
                    Some(g) => {
                        if !g.enabled {
                            (false, "功能已被停用".to_string())
                        } else if g.start_at.is_some_and(|start| now < start) {
                            (
                                false,
                                format!("将于 {} 开放", fmt_ts(g.start_at.unwrap_or_default())),
                            )
                        } else if g.end_at.is_some_and(|end| now > end) {
                            (
                                false,
                                format!("已于 {} 到期", fmt_ts(g.end_at.unwrap_or_default())),
                            )
                        } else {
                            (true, String::new())
                        }
                    }
                };
                FeatureEntitlementView {
                    key: feature.key().to_string(),
                    label: feature.label().to_string(),
                    enabled,
                    start_at: grant.and_then(|g| g.start_at),
                    end_at: grant.and_then(|g| g.end_at),
                    note: grant.and_then(|g| g.note.clone()),
                    reason,
                }
            })
            .collect())
    }
}

/// unix 秒 → 本地时间（服务端下发的是绝对时间，展示给用户要按本地时区）
fn fmt_ts(ts: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(ts, 0)
        .map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| ts.to_string())
}

/// 当前时间，便于调用方统一取值
pub fn now() -> i64 {
    now_unix()
}
