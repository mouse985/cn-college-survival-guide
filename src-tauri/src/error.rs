use serde::Serialize;
use serde::ser::SerializeMap;

/// 传输层中断的细分类型：决定「等一会儿」还是「立刻换连接」
///
/// 三者都来自 reqwest 自己的错误分类（`is_connect/is_timeout/is_request/is_body`），
/// 不依赖错误文案——文案会随库和系统版本变，而这些标志是库内部按 Kind 判定的稳定语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransientKind {
    /// 连不上：DNS / TCP / TLS 建连阶段失败。
    ///
    /// 多半意味着当前没有可用网络（切网中、Doze 断网、信号差），
    /// 这时候连发没有任何意义，只能等。
    Connect,
    /// 连接已作废：请求写出阶段被本地协议栈中止（ECONNABORTED / RESET）。
    ///
    /// socket 在发之前就已经死了，等一秒毫无意义，必须换一条新连接立刻重发。
    Broken,
    /// 已发出去但没等到响应（超时），或响应读到一半断链。
    ///
    /// 网络是通的，只是链路慢；短退避重发一次即可，不能长时间占着唤醒窗口。
    Timeout,
}

impl std::fmt::Display for TransientKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            TransientKind::Connect => "连不上",
            TransientKind::Broken => "连接作废",
            TransientKind::Timeout => "超时",
        })
    }
}

/// 全局错误类型：所有失败直接向上抛，不做降级兜底
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("登录失败: {0}")]
    Login(String),

    /// 青签用户账号（Moonlight 用户库）鉴权失败。
    ///
    /// 与 `Login` 分开：那个是学习通账号登录，文案与处理路径完全不同，
    /// 混用会让「青签登录失败」显示成「学习通登录失败」。
    #[error("账号登录失败: {0}")]
    Auth(String),

    #[error("账号库读写失败: {0}")]
    Store(String),

    #[error("网络请求失败: {0}")]
    Http(String),

    /// 传输层一过性失败：连接被系统中止、被对端重置、超时、读响应体时断链。
    ///
    /// 单独一类而不是混进 `Http`，是因为它和「服务端明确拒绝」有本质区别：
    /// 前者重发一次通常就好（网络切换后旧连接必然作废），后者重发只会放大风控。
    /// 上层据此决定「有界重试」还是「直接抛出」。
    ///
    /// 第二个字段携带细分类型，因为三类中断的重发节奏完全不同：
    /// 连不上要等，连接作废要立刻换新连接，超时要短退避。
    #[error("网络中断({0}): {1}")]
    Transient(TransientKind, String),

    #[error("接口返回异常: {0}")]
    Api(String),

    /// 服务端限流 / 账号级访问限制。
    ///
    /// 与 `Api` 分开：接口没坏、凭证也没过期，只是请求节奏超了阈值。
    /// 正确处置是「停下来等」，继续重试只会把账号推进风控页。
    ///
    /// 实测有两种形态，处置完全不同：
    /// - `errorMsg = 请勿频繁操作`：软限流，`until = None`，冷却几秒后重试一次有意义；
    /// - `errorMsg = 您已被限制访问，解除时间 2026-11-10 16:05:04`：账号级封禁，
    ///   `until` 是解除时刻（unix 秒）。在此之前**任何**请求都只会再吃一次拒绝，
    ///   必须整段停发，而不是每轮再试。
    #[error("请求被限流: {message}")]
    RateLimited { message: String, until: Option<i64> },

    /// 命中学习通验证码。载荷是触发验证码的页面地址，
    /// 由上层转成「需要用户在 WebView 里手动验证」，不会作为普通错误抛给前端。
    #[error("触发学习通验证码: {0}")]
    Captcha(String),

    #[error("会话失效: {0}")]
    Session(String),

    #[error("位置同步失败: {0}")]
    LocationSync(String),

    #[error("网页登录失败: {0}")]
    Platform(String),

    /// 本地终端（PTY 底座）链路失败。与 `Platform` 分开：那边的文案是
    /// 「网页登录失败」，终端错误套上去会误导用户去重新登录。
    #[error("本地终端失败: {0}")]
    LocalShell(String),

    /// 页面结构与适配规则不匹配（站点改版 / 还没适配的站点）。
    /// 与 `Platform` 分开：那边的文案是「网页登录失败」，套在
    /// 「这个页面还没有适配规则」上会让人以为要去重新登录。
    #[error("页面适配失败: {0}")]
    Page(String),

    /// 刷课悬浮窗 / 前台保活链路失败。单独一类：它和网络、平台接口无关，
    /// 混进 `Platform` 会显示成「网页登录失败：尚未授予悬浮窗权限」。
    #[error("悬浮窗失败: {0}")]
    Overlay(String),

    /// 启动自检的权限引导失败（电池优化、自启动、后台弹出界面…）。
    /// 与 `Overlay` 分开：这类失败不影响当前功能，但要如实告诉用户是哪个开关没打开。
    #[error("权限设置失败: {0}")]
    Permission(String),

    /// 版本校验 / 应用内更新失败。与 `Platform` 分开：那边的文案是「网页登录失败」，
    /// 套在「桌面端不支持应用内更新」上会完全误导用户。
    #[error("更新失败: {0}")]
    Update(String),

    #[error("IO 错误: {0}")]
    Io(String),

    /* 禁网工具停用，保留原错误类型。
    /// 禁网工具（Windows 防火墙规则）链路失败。
    /// 与 Io 分开：失败原因几乎都来自 netsh / 提权 / 规则校验，
    /// 前端据此渲染「需要管理员」等针对性引导。
    #[error("禁网失败: {0}")]
    NetBlock(String),
    */

    /// 智能体配置缺失（主动提示场景）：agent 标识哪个智能体，前端据此弹引导卡
    /// 并跳到对应配置页；message 是给用户看的完整说明。
    /// 其余变体前端拿到的是字符串，唯独这个序列化成结构化对象——
    /// 前端 parseNeedsSetup 识别后弹「配置 API」跳转，普通 catch 展示不受影响。
    #[error("{message}")]
    Config { agent: &'static str, message: String },
}

/// 智能体标识 → 前端配置页路由名（前端跳转用，与 App.tsx 的 HomeRoute 对齐）。
/// answer/interview 目前由前端路由表消费（弹卡跳转已支持），后端入口接入 Config
/// 错误时启用对应常量。
pub const AGENT_RESEARCH: &str = "research";
#[allow(dead_code)]
pub const AGENT_ANSWER: &str = "answer";
#[allow(dead_code)]
pub const AGENT_INTERVIEW: &str = "interview";

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        AppError::Io(e.to_string())
    }
}

// 让错误能跨过 Tauri IPC 边界：普通错误前端拿到字符串；
// 配置缺失错误拿到结构化对象（kind/agent/message），驱动「配置 API」引导卡
impl Serialize for AppError {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        if let AppError::Config { agent, message } = self {
            let mut map = serializer.serialize_map(Some(3))?;
            map.serialize_entry("kind", "needs-setup")?;
            map.serialize_entry("agent", agent)?;
            map.serialize_entry("message", message)?;
            return map.end();
        }
        serializer.serialize_str(&self.to_string())
    }
}

pub type Result<T> = std::result::Result<T, AppError>;
