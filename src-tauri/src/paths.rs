//! 数据目录总表 + 旧数据清理
//!
//! ## 为什么要有这一层
//!
//! 以前每个模块各自调 `app_data_dir()` 再 `join("文件名")`，目录结构散落在二十
//! 多处代码里。结果是「账号数据」和「设备数据」混在一个平面目录里，谁也说不清
//! 某个文件属于谁。现在统一从这里取路径，其它模块不许再自己拼。
//!
//! ## 目录形状
//!
//! ```text
//! <data>/
//! ├─ session/auth.json            青签登录态：它是「现在是谁」的唯一依据
//! ├─ shared/                      跟登录无关的设备级数据（参数包、身份、密钥）
//! ├─ logs/                        诊断日志与抓包记录
//! ├─ accounts/<青签账号>/          青签级（父）
//! │   ├─ entitlements.json
//! │   ├─ models/                  模型配置，按智能体分
//! │   │   ├─ answer/               做题助手
//! │   │   ├─ interview/            面试助手
//! │   │   └─ research/             科研助手
//! │   ├─ browser/                 青签级自由浏览器的身份
//! │   ├─ research/                科研数据（原始快照、索引）
//! │   ├─ project_data/            科研会话工程目录
//! │   ├─ work/                    队列断点
//! │   └─ platforms/               平台级（子）
//! │       └─ <平台>/              某一平台（chaoxing / rencaiya）
//! │           └─ <账号>/          平台账号节点：凭据唯一来源
//! │               ├─ store.json   整套 cookie（加密）
//! │               └─ work/        页面证据（exam/ 考试原文、homework/ 作业原文）
//! └─ pyenv/                       Python 环境（位置不变，见下）
//! ```
//!
//! ## 三条硬规矩
//!
//! 1. 未登录青签时不允许写账号数据：需要账号目录的地方调 [`current_account`]，
//!    它会返回「请先登录青签账号」的错误。
//! 2. 切换青签账号不搬数据：甲的目录只在甲登录时被读。
//! 3. 不认旧布局：没有迁移、没有兼容读取、也不主动删旧数据；旧位置的文件
//!    即便留在磁盘上，也不会有任何代码去读它。
//!
//! ## pyenv 为什么保留
//!
//! 它是已经装好第三方包的 Python 环境，属于共享数据而非旧布局残留；pip 安装的
//! 启动器里写死了绝对路径，删掉重建等于让用户重装一遍。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::error::{AppError, Result};
use crate::models::{AgentKind, Platform};

static DATA: OnceLock<PathBuf> = OnceLock::new();
static CACHE: OnceLock<PathBuf> = OnceLock::new();

// ---------------------------------------------------------------------------
// 初始化
// ---------------------------------------------------------------------------

/// 登记两个根目录，并在首次启动时清掉旧布局的文件。
///
/// 必须在本地凭证加密的钥匙就位之后调用（清理要判断哪些文件是旧凭证）。
/// 同一进程重复调用只认第一次。
pub fn init(data: &Path, cache: &Path) -> Result<()> {
    if DATA.get().is_some() {
        return Ok(());
    }
    for dir in [data, cache] {
        fs::create_dir_all(dir)
            .map_err(|e| AppError::Store(format!("创建 {} 失败: {e}", dir.display())))?;
    }
    // 无痕身份每次启动整体清掉：未登录时用它，会话结束不留痕
    let incognito = cache.join("webview-incognito");
    if incognito.exists() {
        fs::remove_dir_all(&incognito)
            .map_err(|e| AppError::Store(format!("清空无痕浏览身份失败: {e}")))?;
    }
    // 短时窗口（认证/考试/验证码）的可丢弃身份目录：每次打开新建一个，
    // 启动时整体清空。凭据只存在于平台账号节点，这里不留任何账号登录态
    let scratch = cache.join("webview-scratch");
    if scratch.exists() {
        fs::remove_dir_all(&scratch)
            .map_err(|e| AppError::Store(format!("清空短时窗口身份失败: {e}")))?;
    }
    let _ = DATA.set(data.to_path_buf());
    let _ = CACHE.set(cache.to_path_buf());
    // 新布局的四个固定目录先建好，后面各模块直接写
    for dir in ["shared", "logs", "session", "accounts"] {
        let path = data.join(dir);
        fs::create_dir_all(&path)
            .map_err(|e| AppError::Store(format!("创建 {} 失败: {e}", path.display())))?;
    }
    Ok(())
}

fn data_root() -> Result<&'static Path> {
    DATA.get()
        .map(PathBuf::as_path)
        .ok_or_else(|| AppError::Store("数据目录尚未初始化（paths::init 未调用）".into()))
}

fn cache_root() -> Result<&'static Path> {
    CACHE.get()
        .map(PathBuf::as_path)
        .ok_or_else(|| AppError::Store("缓存目录尚未初始化（paths::init 未调用）".into()))
}

// ---------------------------------------------------------------------------
// 路径
// ---------------------------------------------------------------------------

/// 设备级共享目录（与登录无关）
pub fn shared() -> Result<PathBuf> {
    ensure(data_root()?.join("shared"))
}

/// 日志根目录
pub fn logs() -> Result<PathBuf> {
    ensure(data_root()?.join("logs"))
}

/// 青签登录态文件
pub fn session_file() -> Result<PathBuf> {
    Ok(ensure(data_root()?.join("session"))?.join("auth.json"))
}

/// 某个青签账号的根目录
pub fn account(id: i64) -> Result<PathBuf> {
    ensure(data_root()?.join("accounts").join(id.to_string()))
}

/// 某个青签账号下、某个智能体的模型配置目录
pub fn models(id: i64, kind: AgentKind) -> Result<PathBuf> {
    ensure(account(id)?.join("models").join(kind.dir_name()))
}

/// 平台级目录：`accounts/<青签id>/platforms/<平台>/<账号>/`
///
/// 三层树：青签账号 → 平台 → 平台账号。节点下的 `webview/` 就是该账号的
/// WebView2 身份（登录完成后整体搬入），认证/考试窗口直接用它，登录态不丢。
pub fn platform_dir(id: i64, platform: Platform, uid: &str) -> Result<PathBuf> {
    ensure(
        account(id)?
            .join("platforms")
            .join(platform.slug())
            .join(safe_segment(uid)),
    )
}

/// 平台账号节点下的页面证据目录：`platforms/<平台>/<账号>/work/<用途>/`
///
/// 作业列表、答题页、封面页、试卷原文都在这里，与 `work/exam/` 同级。
/// 返回前必定建好目录：调用方直接往里写文件，不再各自 `join` 后碰运气。
pub fn platform_work_dir(platform: Platform, uid: &str, purpose: &str) -> Result<PathBuf> {
    ensure(
        platform_dir(current_account()?, platform, uid)?
            .join("work")
            .join(safe_segment(purpose)),
    )
}

/// 青签级自由浏览器的身份目录（不从账号卡片进入的内置浏览器）
pub fn browser_profile(id: i64) -> Result<PathBuf> {
    ensure(account(id)?.join("browser"))
}

/// 科研助手的数据根（快照、索引、内嵌浏览器的身份）
pub fn research_dir(id: i64) -> Result<PathBuf> {
    ensure(account(id)?.join("research"))
}

/// 知识库数据目录（SQLite 单库 knowledge/kb.sqlite）
pub fn knowledge_dir() -> Result<PathBuf> {
    ensure(data_root()?.join("knowledge"))
}

/// 队列断点目录
pub fn work_dir(id: i64) -> Result<PathBuf> {
    ensure(account(id)?.join("work"))
}

/// 未登录青签时的无痕浏览器身份（每次启动清空）
pub fn incognito() -> Result<PathBuf> {
    ensure(cache_root()?.join("webview-incognito"))
}

/// 短时窗口共用的可丢弃浏览器身份目录（按用途/账号区分）
///
/// 目前只有学习通的验证码/考试直达窗口用它：学习通的会话是纯 cookie，
/// 进页前把整套 cookie 注入这份临时身份即可。目录只在缓存里、启动整体清空，
/// 不承载权威凭据——权威凭据始终是平台账号节点。
pub fn webview_scratch(purpose: &str) -> Result<PathBuf> {
    ensure(
        cache_root()?
            .join("webview-scratch")
            .join(safe_segment(purpose)),
    )
}

/// Python 环境（位置不变：pip 启动器写死了绝对路径）
pub fn pyenv() -> Result<PathBuf> {
    ensure(data_root()?.join("pyenv"))
}

/// 做题产物根目录：`<cache>/tools/<平台>/<账号>/`
pub fn tools_root(platform: Platform, uid: &str) -> Result<PathBuf> {
    ensure(
        cache_root()?
            .join("tools")
            .join(platform.slug())
            .join(safe_segment(uid)),
    )
}

/// 做题产物总根（清理器扫这里）
pub fn tools_base() -> Result<PathBuf> {
    ensure(cache_root()?.join("tools"))
}

/// 前端通用导出目录：`<cache>/exports/<kind>/`
///
/// 文档转存、图片落盘这类导出与「哪个账号」无关（也可能发生在未登录时），
/// 所以不进账号目录，单独一块。
pub fn exports_dir(kind: &str) -> Result<PathBuf> {
    ensure(cache_root()?.join("exports").join(kind))
}

/* 停用，保留原实现。
/// 小苑（数学/手写稿）缓存，与账号无关
pub fn xiaoyuan_cache() -> Result<PathBuf> {
    ensure(cache_root()?.join("xiaoyuan"))
}

*/
/// 把整个目录搬到新位置，跨盘也能用（复制后删源）。
///
/// 账号目录在数据盘、webview 登录身份在缓存盘，两者可能不同盘，`rename` 会报
/// 「拒绝访问」；这里退化为递归复制再删，语义仍是「搬走」而不是复制。
pub fn move_dir(from: &Path, to: &Path) -> Result<()> {
    if !from.is_dir() {
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| AppError::Store(format!("创建 {} 失败: {e}", parent.display())))?;
    }
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    copy_dir(from, to)?;
    fs::remove_dir_all(from)
        .map_err(|e| AppError::Store(format!("删除 {} 失败: {e}", from.display())))?;
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)
        .map_err(|e| AppError::Store(format!("创建 {} 失败: {e}", to.display())))?;
    let entries = fs::read_dir(from)
        .map_err(|e| AppError::Store(format!("读取 {} 失败: {e}", from.display())))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let target = to.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &target)?;
        } else {
            fs::copy(&path, &target)
                .map_err(|e| AppError::Store(format!("复制 {} 失败: {e}", path.display())))?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 当前青签账号
// ---------------------------------------------------------------------------

/// 读取 `session/auth.json` 里的账号编号。
///
/// 这里刻意只解析 JSON 而不复用 `user_auth` 的结构体：`user_auth` 自己也要用
/// [`session_file`]，反向依赖会成环。
pub fn current_account() -> Result<i64> {
    current_account_opt()?
        .ok_or_else(|| AppError::Auth("请先登录青签账号：未登录时不保存任何账号数据".into()))
}

/// 同 [`current_account`]，但未登录时返回 `Ok(None)`（内置浏览器允许无痕使用）
pub fn current_account_opt() -> Result<Option<i64>> {
    let path = session_file()?;
    if !path.is_file() {
        return Ok(None);
    }
    let Some(bytes) = crate::secret::open(&path)? else {
        // 认不出来的文件按「未登录」处理，不猜、不降级解析
        return Ok(None);
    };
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|e| AppError::Store(format!("解析登录态失败: {e}")))?;
    Ok(value
        .get("user")
        .and_then(|u| u.get("id"))
        .and_then(|id| id.as_i64()))
}

/// 当前青签账号的根目录
pub fn current_account_dir() -> Result<PathBuf> {
    account(current_account()?)
}

// ---------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------

fn ensure(dir: PathBuf) -> Result<PathBuf> {
    fs::create_dir_all(&dir)
        .map_err(|e| AppError::Store(format!("创建 {} 失败: {e}", dir.display())))?;
    Ok(dir)
}

/// 目录名里只允许字母数字与 `-` `_`：uid 来自站点，可能带奇怪字符
pub fn safe_segment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "_".to_string()
    } else {
        cleaned
    }
}
