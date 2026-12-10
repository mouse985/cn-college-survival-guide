//! 后台挂起实验的诊断日志（临时设施，实验结束可整体删除）
//!
//! 要回答三个问题：
//! 1. 进程被冻结多久之后，服务端开始拒绝/不落库（心跳间隔容忍度）；
//! 2. 「回来进度倒退」是服务端真的回退，还是卡片返回了旧快照；
//! 3. 这一次是「进程被冻结后继续跑」还是「进程被杀后重启」（靠启动分隔行区分）。
//!
//! 落盘位置刻意放在**应用外部目录**（Android: `Android/data/<包名>/files/Documents`）：
//! release 包不可 debuggable，`adb shell run-as` 进不去私有目录，只有这里能 `adb pull`。
//! 每行写完立即 flush：进程被冻死或被杀之前，已经写下的行必须已经落到磁盘。

use regex::Regex;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

/// 日志里绝不允许出现完整 Key / 令牌 / 查询参数
static SECRET_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"sk-[A-Za-z0-9]{16,}").expect("Key 脱敏正则"));
static BEARER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)bearer\s+[A-Za-z0-9._\-]+").expect("Bearer 脱敏正则"));
static QUERY_SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(token|ak|access_token)=[^&\s"']+"#).expect("查询参数脱敏正则")
});
static COOKIE_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)cookie:\s*.*").expect("Cookie 脱敏正则"));

/// 统一脱敏：所有日志在落盘前都经过这里
fn redact(msg: &str) -> String {
    let mut out = SECRET_KEY
        .replace_all(msg, |caps: &regex::Captures<'_>| {
            let s = caps.get(0).map(|m| m.as_str()).unwrap_or_default();
            if s.len() > 12 {
                format!("{}****{}", &s[..6], &s[s.len() - 3..])
            } else {
                "sk-****".to_string()
            }
        })
        .into_owned();
    out = BEARER.replace_all(&out, "Bearer ***").into_owned();
    out = QUERY_SECRET.replace_all(&out, "$1=***").into_owned();
    out = COOKIE_LINE.replace_all(&out, "Cookie: ***").into_owned();
    out
}

/// 初始化日志文件。重复调用不会切换路径，只在第一次生效。
pub fn init(dir: &Path) -> std::io::Result<()> {
    init_as(dir, "study_diag.log")
}

/// 同 [`init`]，但可指定文件名。
///
/// 高权限进程必须走这一条：它以最高权限运行，若先由它创建日志文件，
/// 文件会带上 High 完整性标签，之后普通权限的 UI 进程再追加就会被系统拒绝
/// （写上去不报错但一个字节都进不去）。两个进程各写一份，互不干扰。
pub fn init_as(dir: &Path, file: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(file);
    let _ = LOG_PATH.set(path.clone());
    log(
        "app",
        &format!(
            "进程启动 pid={} 日志={}",
            std::process::id(),
            path.display()
        ),
    );
    Ok(())
}

/// 追加一行日志。未初始化时静默跳过，不影响主流程。
pub fn log(tag: &str, msg: &str) {
    let line = {
        let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        format!("{ts} [{tag}] {}\n", redact(msg))
    };
    let Some(path) = LOG_PATH.get() else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = file.write_all(line.as_bytes());
        // 冻结/杀进程不会给我们收尾的机会，必须每行落盘
        let _ = file.flush();
    }
}

/// 把一段原始响应留档到日志同级的 `debug/` 目录，用来事后看服务端到底下发了什么。
///
/// 只用于排障：文件名带毫秒时间戳，同一次运行不会互相覆盖，也不会污染日记本体。
pub fn dump(name: &str, body: &str) {
    let Some(log_path) = LOG_PATH.get() else {
        return;
    };
    let Some(dir) = log_path.parent() else {
        return;
    };
    let dir = dir.join("debug");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let stamp = chrono::Local::now().format("%H%M%S%.3f");
    let path = dir.join(format!("{name}-{stamp}.txt"));
    let _ = std::fs::write(&path, body);
    log(
        "dump",
        &format!("已留存 {name}（{} 字节）→ {}", body.len(), path.display()),
    );
}

/// 墙钟毫秒。日志里的间隔必须是墙钟，`Instant` 在安卓上不含深睡时间。
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
