#[cfg(target_os = "linux")]
mod bwrap;
mod denial;
pub mod linux;
mod linux_pid_namespace;
#[cfg(unix)]
mod linux_policy;
mod manager;
pub mod policy_transforms;
mod sandbox_integrity;
#[cfg(target_os = "macos")]
pub mod seatbelt;
mod spawn;
mod terminal_queries;
mod violation;
mod windows;
// [qingqian] codex-mxc-sandbox 未 vendor（mxc-sdk 为外部 git 仓库），MXC 后端剥除，
// windows_mxc.rs 已删除；SandboxType::WindowsMxc 变体保留但永不选中。

#[cfg(target_os = "linux")]
pub use bwrap::ExecutableCandidate;
#[cfg(target_os = "linux")]
pub use bwrap::find_executable_in_search_paths;
#[cfg(target_os = "linux")]
pub use bwrap::find_pre_sandbox_executable_in_path;
#[cfg(target_os = "linux")]
pub use bwrap::find_system_bwrap_in_path;
#[cfg(target_os = "linux")]
pub use bwrap::system_bwrap_warning;
pub use codex_protocol::permissions::compatibility_sandbox_policy_for_permission_profile;
pub use codex_windows_sandbox::WindowsSandboxProxySettingsMode;
pub use denial::is_likely_executor_managed_sandbox_denied;
pub use denial::is_likely_sandbox_denied;
pub use linux_pid_namespace::LinuxSandboxPidNamespace;
pub use manager::SandboxCommand;
pub use manager::SandboxExecRequest;
pub use manager::SandboxExecutables;
pub use manager::SandboxManager;
pub use manager::SandboxNetwork;
pub use manager::SandboxSelection;
pub use manager::SandboxTransformError;
pub use manager::SandboxTransformRequest;
pub use manager::SandboxType;
pub use manager::SandboxablePreference;
pub use manager::get_platform_sandbox;
pub use manager::launch::WrappedSandboxCommand;
pub use manager::with_managed_mitm_ca_readable_root;
pub use sandbox_integrity::FileContentsChecker;
pub use sandbox_integrity::IntegrityFinding;
pub use sandbox_integrity::IntegrityFindingDetails;
pub use sandbox_integrity::SandboxIntegrityRequest;
pub use spawn::SpawnOptions;
pub use spawn::SpawnRequest;
pub use spawn::WindowsSandboxSpawnRequest;
pub use spawn::spawn_process;
pub use violation::FileSystemSandboxViolation;
pub use violation::FileSystemSandboxViolationReason;
pub use violation::NetworkSandboxViolation;
pub use violation::SandboxViolationBackend;
pub use violation::SandboxViolationEvent;
pub use violation::record_filesystem_sandbox_violation;
pub use violation::record_network_sandbox_violation;
pub use violation::record_sandbox_violation;
pub use windows::WindowsSandboxFilesystemOverrides;
pub use windows::executor_managed_proxy_routing;
pub use windows::managed_proxy_routing_for_windows_sandbox;
pub use windows::permission_profile_supports_windows_restricted_token_sandbox;
pub use windows::resolve_windows_elevated_filesystem_overrides;
pub use windows::resolve_windows_restricted_token_filesystem_overrides;
pub use windows::windows_sandbox_uses_elevated_backend;

// [qingqian] 原 From<SandboxTransformError> for CodexErr 实现删除：CodexErr 属 codex-protocol
// 的错误全集（拖 auth/http-client 内部链），青签不 vendor；错误映射在青签 terminal 层做。

#[cfg(not(target_os = "linux"))]
pub fn system_bwrap_warning(
    _permission_profile: &codex_protocol::models::PermissionProfile,
    _sandbox_policy_cwd: &std::path::Path,
) -> Option<String> {
    None
}
