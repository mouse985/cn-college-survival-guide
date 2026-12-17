//! 诊断日志：三大智能体各自一份文件，系统杂项留在主文件
//!
//! 分工即文件：
//! - `answer_diag.log`   做题助手（行首标记 `(主控)` / `(做题)`）
//! - `interview_diag.log` 面试助手（行首标记 `(主控)` / `(面试者)`）
//! - `research_diag.log`  科研助手（行首标记 `(科研助手)`）
//! - 其余 tag（core/app/ai/queue/…）留在主文件，不加子标记
//!
//! 落盘位置刻意放在**应用外部目录**（Android: `Android/data/<包名>/files/Documents`）：
//! release 包不可 debuggable，`adb shell run-as` 进不去私有目录，只有这里能 `adb pull`。
//! 每行写完立即 flush：进程被冻死或被杀之前，已经写下的行必须已经落到磁盘。

use regex::Regex;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static SYSTEM_LOG: OnceLock<PathBuf> = OnceLock::new();
static ANSWER_LOG: OnceLock<PathBuf> = OnceLock::new();
static INTERVIEW_LOG: OnceLock<PathBuf> = OnceLock::new();
static RESEARCH_LOG: OnceLock<PathBuf> = OnceLock::new();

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

/// 一条日志的去向：写哪个文件、行首标哪个子智能体
enum Route {
    /// 主文件，无子标记
    System,
    /// 做题助手：`(主控)` 或 `(做题)`——做题智能体自己的模块标做题，其余标主控
    Answer(&'static str),
    /// 面试助手：`(主控)` 或 `(面试者)`
    Interview(&'static str),
    /// 科研助手：单体循环，全部标 `(科研助手)`
    Research,
}

fn route(tag: &str) -> Route {
    if tag == "research" {
        return Route::Research;
    }
    if tag == "interview" || tag.starts_with("interview.") {
        let sub = if tag == "interview.answerer" {
            "面试者"
        } else {
            "主控"
        };
        return Route::Interview(sub);
    }
    // 做题助手：做题智能体内部（含它的工具层与新一代循环）标「做题」，
    // 取卷/供给/判断/回填等主控动作与场景适配器全部标「主控」
    match tag {
        "agent" | "agent_next" | "solver" => Route::Answer("做题"),
        "cert" | "cert.multi.one" | "rencaiya" | "web" | "web.bridge" | "web.render"
        | "web.tier" | "web.search" | "web.cache" | "work" | "quiz" | "survey" | "homework"
        | "answer" | "answer.selfcheck" | "doc" | "control" | "exam" | "facecam" | "capture" => {
            Route::Answer("主控")
        }
        _ => Route::System,
    }
}

/// 初始化日志文件。重复调用不会切换路径，只在第一次生效。
pub fn init(dir: &Path) -> std::io::Result<()> {
    init_as(dir, "study_diag.log")
}

/// 同 [`init`]，但主文件可指定文件名（三大智能体文件名固定派生）。
///
/// 高权限进程必须走这一条：它以最高权限运行，若先由它创建日志文件，
/// 文件会带上 High 完整性标签，之后普通权限的 UI 进程再追加就会被系统拒绝
/// （写上去不报错但一个字节都进不去）。两个进程各写一份，互不干扰。
pub fn init_as(dir: &Path, file: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let _ = SYSTEM_LOG.set(dir.join(file));
    let _ = ANSWER_LOG.set(dir.join("answer_diag.log"));
    let _ = INTERVIEW_LOG.set(dir.join("interview_diag.log"));
    let _ = RESEARCH_LOG.set(dir.join("research_diag.log"));
    log(
        "app",
        &format!(
            "进程启动 pid={} 日志={}",
            std::process::id(),
            dir.join(file).display()
        ),
    );
    Ok(())
}

/// 追加一行日志。对应文件未初始化时静默跳过，不影响主流程。
pub fn log(tag: &str, msg: &str) {
    let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let body = redact(msg);
    let (path, line) = match route(tag) {
        Route::System => match SYSTEM_LOG.get() {
            Some(path) => (path, format!("{ts} [{tag}] {body}\n")),
            None => return,
        },
        Route::Answer(sub) => match ANSWER_LOG.get() {
            Some(path) => (path, format!("{ts} ({sub})[{tag}] {body}\n")),
            None => return,
        },
        Route::Interview(sub) => match INTERVIEW_LOG.get() {
            Some(path) => (path, format!("{ts} ({sub})[{tag}] {body}\n")),
            None => return,
        },
        Route::Research => match RESEARCH_LOG.get() {
            Some(path) => (path, format!("{ts} (科研助手)[{tag}] {body}\n")),
            None => return,
        },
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

#[tauri::command]
pub fn client_diag(tag: String, msg: String) {
    let tag = tag.trim();
    let tag = if tag.is_empty() { "ui" } else { tag };
    log("research", &format!("[UI/{tag}] {msg}"));
}

/// 把一段原始响应留档到主日志同级的 `debug/` 目录，用来事后看服务端到底下发了什么。
///
/// 只用于排障：文件名带毫秒时间戳，同一次运行不会互相覆盖，也不会污染日记本体。
pub fn dump(name: &str, body: &str) {
    let Some(log_path) = SYSTEM_LOG.get() else {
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
