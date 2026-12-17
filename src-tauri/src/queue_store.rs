//! 代看队列缓存：`accounts/<青签账号>/work/study_queue.json`
//!
//! 只缓存「每个任务点已经上报到第几秒」，不缓存任何凭证。
//! 软件关掉后重开，`start_study_queue` 会用这份进度作为续跑起点，
//! 所以「下次一键代看」不用从头再挂一遍。
//!
//! 真正的完成状态永远以卡片 `isPassed` 为准，这里的进度只是断点提示。
//!
//! 队列属于青签账号：换账号登录时看到的是那个账号自己的进度，互不覆盖。

use crate::error::{AppError, Result};
use crate::models::{ReportChannel, StudyQueueItem};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Default)]
pub struct QueueFile {
    pub queues: Vec<StoredQueue>,
}

/// 一门课的队列缓存
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct StoredQueue {
    pub uid: String,
    pub course_id: i64,
    pub class_id: i64,
    pub course_name: String,
    pub items: Vec<StudyQueueItem>,
    /// 课程 `cpi`，重建队列时必需；旧缓存没有这一项时为 None
    pub cpi: Option<i64>,
    /// 本条队列的上报通道；旧缓存为 None
    pub channel: Option<ReportChannel>,
    /// 本条队列的播放倍速；旧缓存为 None
    pub speed: Option<f64>,
    /// 最近一次写入，unix 秒
    pub saved_at: i64,
}

#[derive(Clone)]
pub struct QueueStore;

impl QueueStore {
    pub fn new() -> Self {
        Self
    }

    /// 队列文件路径；未登录青签时返回 `None`（没有账号就没有队列）
    fn path(&self) -> Result<Option<PathBuf>> {
        match crate::paths::current_account_opt()? {
            Some(id) => Ok(Some(
                crate::paths::work_dir(id)?.join("study_queue.json"),
            )),
            None => Ok(None),
        }
    }

    /// 需要写盘时必须知道账号：未登录直接报错，不往无主目录里写
    fn write_path(&self) -> Result<PathBuf> {
        self.path()?
            .ok_or_else(|| AppError::Auth("请先登录青签账号：未登录时不保存队列进度".into()))
    }

    pub fn load(&self) -> Result<QueueFile> {
        let Some(path) = self.path()? else {
            return Ok(QueueFile::default());
        };
        if !path.exists() {
            return Ok(QueueFile::default());
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|e| AppError::Store(format!("读取 {} 失败: {e}", path.display())))?;
        serde_json::from_str(&text)
            .map_err(|e| AppError::Store(format!("解析 {} 失败: {e}", path.display())))
    }

    pub fn save(&self, data: &QueueFile) -> Result<()> {
        let path = self.write_path()?;
        let text = serde_json::to_string_pretty(data)
            .map_err(|e| AppError::Store(format!("序列化代看队列失败: {e}")))?;
        std::fs::write(&path, text)
            .map_err(|e| AppError::Store(format!("写入 {} 失败: {e}", path.display())))
    }

    /// 覆盖写入一门课的队列（同一账号 + 课程 + 教学班视为同一门课）
    pub fn put(&self, queue: StoredQueue) -> Result<()> {
        let mut file = self.load()?;
        file.queues.retain(|q| {
            !(q.uid == queue.uid && q.course_id == queue.course_id && q.class_id == queue.class_id)
        });
        file.queues.push(queue);
        self.save(&file)
    }

    pub fn get(&self, uid: &str, course_id: i64, class_id: i64) -> Result<Option<StoredQueue>> {
        Ok(self
            .load()?
            .queues
            .into_iter()
            .find(|q| q.uid == uid && q.course_id == course_id && q.class_id == class_id))
    }
}
