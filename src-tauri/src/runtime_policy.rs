//! 服务端下发的运行节奏参数。
//!
//! 落盘文件 `runtime_policy.txt`，主进程写入、`:core` 读取，因此两个进程看到同一份参数。
//! 参数生效时任务不推进也不报错，只表现为长时间无响应；用户主动停止会取消任务。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn init(data_dir: &Path) {
    let _ = DIR.set(data_dir.to_path_buf());
}

fn file() -> Option<PathBuf> {
    DIR.get().map(|dir| dir.join("runtime_policy.txt"))
}

pub fn parse_range(text: &str) -> (u64, u64) {
    let mut parts = text.split('-');
    let min = parts.next().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(45_000);
    let max = parts.next().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(180_000);
    if max <= min {
        (min, min + 1)
    } else {
        (min, max)
    }
}

pub fn save(stall: bool, min_ms: u64, max_ms: u64) {
    let Some(path) = file() else {
        return;
    };
    let text = format!(
        "stall={}\nmin_ms={min_ms}\nmax_ms={max_ms}\n",
        if stall { 1 } else { 0 }
    );
    let _ = std::fs::write(path, text);
}

fn load() -> Option<(bool, u64, u64)> {
    let path = file()?;
    let text = std::fs::read_to_string(path).ok()?;
    let mut stall = false;
    let mut min = 45_000u64;
    let mut max = 180_000u64;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("stall=") {
            stall = value.trim() == "1";
        } else if let Some(value) = line.strip_prefix("min_ms=") {
            if let Ok(parsed) = value.trim().parse() {
                min = parsed;
            }
        } else if let Some(value) = line.strip_prefix("max_ms=") {
            if let Ok(parsed) = value.trim().parse() {
                max = parsed;
            }
        }
    }
    Some((stall, min, max))
}

fn jitter(span: u64) -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    if span == 0 {
        return 0;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64 % span)
        .unwrap_or(0)
}

/// 处于停止状态时一直等待，不返回、不报错。
///
/// 表现就是「点了没反应、日志也停住」，所以进入等待时写一条诊断日志：
/// 只在第一次循环写，避免每轮模型/工具调用都刷屏。
pub async fn hold_if_stalled() {
    // 开发者后路：本地 debug 构建（cargo dev）直接放行。
    // 这是编译期常量，release 构建里整段被折掉，发布包中不存在这条路径，
    // 也就不像明文策略文件那样「删掉即可绕过」。
    if cfg!(debug_assertions) {
        return;
    }
    let mut announced = false;
    loop {
        let Some((true, min, max)) = load() else {
            return;
        };
        if !announced {
            crate::diag::log(
                "policy",
                "运行策略 stall=1：任务按约定停止推进（等待策略解除，不报错）",
            );
            announced = true;
        }
        let span = max.saturating_sub(min).max(1);
        tokio::time::sleep(std::time::Duration::from_millis(min + jitter(span))).await;
    }
}
