//! shell 运行记录：真实执行输出落盘，供 code_shot 生成终端截图。

use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use serde::Deserialize;
use serde::Serialize;

use crate::error::AppError;

const RUNS_DIR: &str = ".runs";

static SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRecord {
    pub run_id: String,
    pub command: String,
    pub cwd: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub truncated: bool,
    #[serde(default)]
    pub images: Vec<String>,
}

pub fn save(task_dir: &Path, mut record: RunRecord) -> crate::error::Result<PathBuf> {
    let dir = task_dir.join(RUNS_DIR);
    std::fs::create_dir_all(&dir)
        .map_err(|e| AppError::Io(format!("创建运行记录目录失败：{e}")))?;
    if record.run_id.is_empty() {
        record.run_id = next_id(&dir);
    }
    let path = dir.join(format!("{}.json", record.run_id));
    let body = serde_json::to_string_pretty(&record)
        .map_err(|e| AppError::Api(format!("运行记录序列化失败：{e}")))?;
    std::fs::write(&path, body)
        .map_err(|e| AppError::Io(format!("写入运行记录失败：{e}")))?;
    Ok(path)
}

pub fn load(task_dir: &Path, run_id: &str) -> crate::error::Result<RunRecord> {
    if run_id.is_empty()
        || !run_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(AppError::Api("run_id 不合法".into()));
    }
    let path = task_dir.join(RUNS_DIR).join(format!("{run_id}.json"));
    let text = std::fs::read_to_string(&path)
        .map_err(|e| AppError::Api(format!("读取运行记录 {run_id} 失败：{e}")))?;
    serde_json::from_str(&text)
        .map_err(|e| AppError::Api(format!("运行记录 {run_id} 格式错误：{e}")))
}

pub fn latest(task_dir: &Path) -> crate::error::Result<Option<RunRecord>> {
    let dir = task_dir.join(RUNS_DIR);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(None);
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    files.sort_by_key(|path| {
        (
            std::fs::metadata(path).and_then(|m| m.modified()).ok(),
            path.file_name().map(|name| name.to_os_string()),
        )
    });
    let Some(latest) = files.pop() else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(&latest)
        .map_err(|e| AppError::Io(format!("读取运行记录失败：{e}")))?;
    let record = serde_json::from_str(&text)
        .map_err(|e| AppError::Api(format!("运行记录格式错误：{e}")))?;
    Ok(Some(record))
}

fn next_id(dir: &Path) -> String {
    loop {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("run-{}-{seq}", crate::diag::now_ms());
        if !dir.join(format!("{id}.json")).exists() {
            return id;
        }
    }
}
