// [qingqian] 从 codex-rs/protocol/src/config_types.rs 裁剪：只保留 Windows 沙箱档位与
// 代理设置模式（原文件 L305-325）。其余配置类型（ShellEnvironmentPolicy 等）不复制。
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use strum_macros::Display;
use ts_rs::TS;

#[derive(
    Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Display, JsonSchema, TS,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum WindowsSandboxLevel {
    #[default]
    Disabled,
    RestrictedToken,
    Elevated,
}

/// Controls whether a Windows sandbox launch reconciles persistent proxy settings or preserves
/// the settings established by another launch.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum WindowsSandboxProxySettingsMode {
    #[default]
    Reconcile,
    Preserve,
}
