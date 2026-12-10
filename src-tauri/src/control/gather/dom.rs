//! DOM 采集：整页快照 → 一次抽取 → 逐题交出
//!
//! 设计见 `docs/主控智能体-设计.md` 第 4.2 与 4.5 节。抽取只发生一次
//! （整页），之后逐题交给调度器；抽取阶段被跳过的题会记录原因，不静默丢失。

use std::collections::VecDeque;

use crate::error::{AppError, Result};

use super::super::extract::{Extractor, PageSnapshot};
use super::super::ir::QuestionIR;
use super::Gather;

/// DOM 采集器
pub struct DomGather<E: Extractor> {
    extractor: E,
    snapshot: Option<PageSnapshot>,
    items: VecDeque<QuestionIR>,
    loaded: bool,
}

impl<E: Extractor> DomGather<E> {
    pub fn new(extractor: E, snapshot: PageSnapshot) -> Self {
        Self {
            extractor,
            snapshot: Some(snapshot),
            items: VecDeque::new(),
            loaded: false,
        }
    }

    /// 首次取题时执行整页抽取
    async fn ensure_loaded(&mut self) -> Result<()> {
        if self.loaded {
            return Ok(());
        }
        self.loaded = true;
        let snapshot = self
            .snapshot
            .take()
            .ok_or_else(|| AppError::Api("页面快照只能抽取一次".to_string()))?;
        let report = self.extractor.extract(&snapshot).await?;
        for (index, reason) in &report.skipped {
            crate::diag::log(
                "control",
                &format!("抽取跳过第 {index} 题：{reason}"),
            );
        }
        self.items.extend(report.questions);
        Ok(())
    }
}

impl<E: Extractor> Gather for DomGather<E> {
    async fn next(&mut self) -> Result<Option<QuestionIR>> {
        self.ensure_loaded().await?;
        Ok(self.items.pop_front())
    }
}
