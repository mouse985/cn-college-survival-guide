// [qingqian] 本地错误子集：替代 codex_protocol::error::CodexErr / SandboxErr。
// codex 的错误全集拖 auth/http-client 等内部链不 vendor；这里只保留 terminal
// 执行栈实际产生的变体，AppError::LocalShell 在青签边界做最终映射。
use std::fmt;
use std::io;

use codex_protocol::exec_output::ExecToolCallOutput;

/// 受管网络的策略裁决载荷。青签无受管网络代理，恒为 None，占位保留字段形状。
#[derive(Debug, Clone)]
pub struct NetworkPolicyDecisionPayload;

/// 沙箱执行失败的归因（形状照 codex_protocol::error::SandboxErr）。
#[derive(Debug)]
pub enum SandboxErr {
    /// 沙箱拒绝执行：命令以异常退出码结束，疑似越权写操作被拦截。
    Denied {
        output: Box<ExecToolCallOutput>,
        network_policy_decision: Option<NetworkPolicyDecisionPayload>,
    },
    /// 命令超时被杀。
    Timeout { output: Box<ExecToolCallOutput> },
    /// 命令被信号杀死（unix）。
    Signal(i32),
}

impl fmt::Display for SandboxErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SandboxErr::Denied { output, .. } => write!(
                f,
                "sandbox denied exec error, exit code: {}, stdout: {}, stderr: {}",
                output.exit_code, output.stdout.text, output.stderr.text
            ),
            SandboxErr::Timeout { .. } => write!(f, "command timed out"),
            SandboxErr::Signal(code) => write!(f, "command was killed by a signal ({code})"),
        }
    }
}

/// 终端执行栈的本地错误（变体集 = exec.rs/sandboxing.rs 实际用到的 CodexErr 子集）。
#[derive(Debug)]
pub enum CodexErr {
    Io(io::Error),
    InvalidRequest(String),
    UnsupportedOperation(String),
    Sandbox(SandboxErr),
}

impl fmt::Display for CodexErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CodexErr::Io(err) => write!(f, "io error: {err}"),
            CodexErr::InvalidRequest(msg) => write!(f, "invalid request: {msg}"),
            CodexErr::UnsupportedOperation(msg) => write!(f, "unsupported operation: {msg}"),
            CodexErr::Sandbox(err) => write!(f, "sandbox error: {err}"),
        }
    }
}

impl std::error::Error for CodexErr {}

impl From<io::Error> for CodexErr {
    fn from(err: io::Error) -> Self {
        CodexErr::Io(err)
    }
}

impl From<codex_sandboxing::SandboxTransformError> for CodexErr {
    fn from(err: codex_sandboxing::SandboxTransformError) -> Self {
        match err {
            error @ codex_sandboxing::SandboxTransformError::InvalidPolicy(_)
            | error @ codex_sandboxing::SandboxTransformError::InvalidCommandCwd { .. }
            | error @ codex_sandboxing::SandboxTransformError::InvalidSandboxPolicyCwd { .. } => {
                CodexErr::InvalidRequest(error.to_string())
            }
            error @ codex_sandboxing::SandboxTransformError::SandboxUnavailable => {
                CodexErr::UnsupportedOperation(error.to_string())
            }
            codex_sandboxing::SandboxTransformError::MissingLinuxSandboxExecutable => {
                CodexErr::UnsupportedOperation(
                    "linux sandbox executable was not provided".to_string(),
                )
            }
            codex_sandboxing::SandboxTransformError::EnvironmentNetworkProxy(message) => {
                CodexErr::UnsupportedOperation(message)
            }
            codex_sandboxing::SandboxTransformError::WindowsMxcPreparation(message) => {
                CodexErr::UnsupportedOperation(message)
            }
            #[cfg(not(target_os = "macos"))]
            codex_sandboxing::SandboxTransformError::SeatbeltUnavailable => {
                CodexErr::UnsupportedOperation(
                    "seatbelt sandbox is only available on macOS".to_string(),
                )
            }
            #[cfg(target_os = "windows")]
            codex_sandboxing::SandboxTransformError::WindowsSandboxPreparation(message) => {
                CodexErr::UnsupportedOperation(message)
            }
        }
    }
}

pub type Result<T> = std::result::Result<T, CodexErr>;
