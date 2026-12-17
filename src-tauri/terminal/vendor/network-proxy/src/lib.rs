// [qingqian] codex-network-proxy 占位实现：青签无受管网络代理（MITM 代理栈未 vendor）。
// 以下类型只出现在 sandboxing/exec 的数据流里，恒以 None 出现，不会被构造。
// 方法形状按 vendored sandboxing 的实际调用面保留（prepare_for_optional_environment /
// into_sandbox_inputs 等），行为与「代理未配置」一致。
use std::collections::HashMap;

use codex_utils_absolute_path::AbsolutePathBuf;
use serde::Serialize;

/// 受管网络代理句柄。青签下恒为 None。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkProxy;

impl NetworkProxy {
    /// 真实实现会把代理路由写进子进程 env；青签无代理，本方法不会被调用。
    pub fn apply_to_env(&self, _env: &mut HashMap<String, String>) -> anyhow::Result<()> {
        Ok(())
    }

    /// 真实实现会按代理配置改写子进程 env 并准备沙箱网络上下文；
    /// 青签无代理，本方法不会被调用。
    pub fn prepare_for_optional_environment(
        &self,
        env: HashMap<String, String>,
        _environment_id: Option<&str>,
    ) -> anyhow::Result<PreparedProxyEnvironment> {
        Ok(PreparedProxyEnvironment {
            env,
            sandbox_context: PreparedNetworkRoute,
        })
    }

    /// 真实实现按代理路由返回限制 SID；无代理时为 None。
    pub fn network_proxy_restricting_sid(&self, _environment_id: Option<&str>) -> Option<String> {
        None
    }
}

/// 代理为子进程准备好的环境与待转换路由。
#[derive(Debug, Clone)]
pub struct PreparedProxyEnvironment {
    pub env: HashMap<String, String>,
    pub sandbox_context: PreparedNetworkRoute,
}

/// 已就绪的代理网络路由。青签下恒为 None。
#[derive(Debug, Clone)]
pub struct PreparedNetworkRoute;

impl PreparedNetworkRoute {
    /// 真实实现把路由拆成沙箱上下文 + MITM CA 信任包路径；青签下不会被调用。
    pub fn into_sandbox_inputs(
        self,
        _env: &HashMap<String, String>,
    ) -> (ManagedNetworkSandboxContext, Option<AbsolutePathBuf>) {
        (ManagedNetworkSandboxContext::default(), None)
    }
}

/// 代理流量在 Windows 沙箱下的路由方式（枚举形状照原 crate）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedProxyRouting {
    DedicatedListeners,
    SharedIngress,
}

/// 受管网络的沙箱上下文（linux 路径会读 transparent_tcp 字段；青签下不会构造）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct ManagedNetworkSandboxContext {
    pub transparent_tcp: bool,
}

/// 代理拦截的请求记录。青签无代理，不会产生。
#[derive(Debug, Clone)]
pub struct BlockedRequest {
    pub host: String,
    pub reason: String,
    pub client: Option<String>,
    pub method: Option<String>,
    pub mode: Option<NetworkMode>,
    pub protocol: String,
    pub decision: Option<String>,
    pub source: Option<String>,
    pub port: Option<u16>,
    pub timestamp: i64,
}

/// 受管网络的代理模式（数据形状照原 crate；青签下不会构造）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkMode {
    Enabled,
    Disabled,
}
