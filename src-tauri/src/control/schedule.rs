//! 调度骨架：单槽工作台与状态机
//!
//! 设计见 `docs/主控智能体-设计.md` 第 6 节。两条硬规则：
//!
//! 1. **单槽工作台**：主观题同一时刻最多只有一题在上下文里；工作台未释放时
//!    装下一题直接报错，不做自动覆盖。这是「防批量」的结构性保证。
//! 2. **非法状态转移直接报错**：不做自动修复，避免把流程错误藏起来。

use crate::error::{AppError, Result};

/// 主控流程阶段
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Gathering,
    Normalizing,
    Batching,
    /// 客观题/填空题：一次作答一批
    SolvingBatch,
    Validating,
    Writing,
    /// 主观题：工作台装入一题
    Staged,
    /// 主观题作答中
    Solving,
    Verifying,
    Finishing,
    Done,
}

impl Phase {
    /// 是否允许从当前阶段转移到 `next`
    pub fn can_go(self, next: Phase) -> bool {
        use Phase::*;
        matches!(
            (self, next),
            (Idle, Gathering)
                | (Gathering, Normalizing)
                | (Normalizing, Batching)
                | (Batching, SolvingBatch)
                | (Batching, Staged)
                | (SolvingBatch, Validating)
                | (Validating, Writing)
                | (Staged, Solving)
                | (Solving, Verifying)
                | (Verifying, Writing)
                | (Writing, Batching)
                | (Writing, Staged)
                | (Writing, Finishing)
                | (Batching, Finishing)
                | (Finishing, Done)
        )
    }
}

/// 单槽工作台：最多容纳一道题
#[derive(Debug, Default)]
pub struct Workbench {
    current: Option<String>,
}

impl Workbench {
    pub fn new() -> Self {
        Self { current: None }
    }

    /// 当前占用的题号
    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    pub fn is_empty(&self) -> bool {
        self.current.is_none()
    }

    /// 装入一题；工作台非空直接报错
    pub fn stage(&mut self, qid: impl Into<String>) -> Result<()> {
        if let Some(current) = &self.current {
            return Err(AppError::Api(format!(
                "工作台仍被题 {current} 占用，先释放再装入下一题"
            )));
        }
        let qid = qid.into();
        if qid.trim().is_empty() {
            return Err(AppError::Api("装入工作台的 qid 不能为空".into()));
        }
        self.current = Some(qid);
        Ok(())
    }

    /// 释放当前题，返回题号；工作台为空时报错
    pub fn release(&mut self) -> Result<String> {
        self.current
            .take()
            .ok_or_else(|| AppError::Api("工作台为空，没有可释放的题".into()))
    }

    /// 收尾前确认工作台已清空
    pub fn ensure_empty(&self) -> Result<()> {
        match &self.current {
            Some(current) => Err(AppError::Api(format!(
                "工作台仍有题 {current} 未释放，不允许收尾"
            ))),
            None => Ok(()),
        }
    }
}

/// 调度器：阶段 + 工作台
pub struct Scheduler {
    phase: Phase,
    workbench: Workbench,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl Scheduler {
    pub fn new() -> Self {
        Self {
            phase: Phase::Idle,
            workbench: Workbench::new(),
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn workbench(&self) -> &Workbench {
        &self.workbench
    }

    /// 推进到下一阶段；非法转移直接报错
    pub fn advance(&mut self, next: Phase) -> Result<()> {
        if !self.phase.can_go(next) {
            return Err(AppError::Api(format!(
                "非法状态转移：{:?} → {:?}",
                self.phase, next
            )));
        }
        self.phase = next;
        Ok(())
    }

    /// 主观题：从 Batching 装入一题并进入 Staged
    pub fn stage(&mut self, qid: impl Into<String>) -> Result<()> {
        if self.phase != Phase::Batching {
            return Err(AppError::Api(format!(
                "只有 Batching 阶段可以装入题目，当前是 {:?}",
                self.phase
            )));
        }
        self.workbench.stage(qid)?;
        self.advance(Phase::Staged)
    }

    /// 主观题：释放工作台
    ///
    /// 只释放槽位，不改变阶段——下一步是 Batching（下一题）还是 Finishing
    /// 由调用方决定，避免把「还有没有题」的知识塞进调度器。
    pub fn release(&mut self) -> Result<String> {
        self.workbench.release()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workbench_holds_exactly_one() {
        let mut bench = Workbench::new();
        bench.stage("q1").unwrap();
        assert_eq!(bench.current(), Some("q1"));
        let err = bench.stage("q2").unwrap_err();
        assert!(err.to_string().contains("占用"));
        assert_eq!(bench.current(), Some("q1"));
    }

    #[test]
    fn release_then_stage_next() {
        let mut bench = Workbench::new();
        bench.stage("q1").unwrap();
        assert_eq!(bench.release().unwrap(), "q1");
        assert!(bench.is_empty());
        bench.stage("q2").unwrap();
        assert_eq!(bench.current(), Some("q2"));
    }

    #[test]
    fn empty_release_errors() {
        let mut bench = Workbench::new();
        assert!(bench.release().is_err());
    }

    #[test]
    fn empty_qid_is_rejected() {
        let mut bench = Workbench::new();
        assert!(bench.stage("   ").is_err());
        assert!(bench.is_empty());
    }

    #[test]
    fn ensure_empty_blocks_unfinished_question() {
        let mut bench = Workbench::new();
        assert!(bench.ensure_empty().is_ok());
        bench.stage("q1").unwrap();
        assert!(bench.ensure_empty().is_err());
    }

    #[test]
    fn illegal_transition_is_rejected() {
        let mut scheduler = Scheduler::new();
        // 还没采集就切到做题
        assert!(scheduler.advance(Phase::SolvingBatch).is_err());
        assert_eq!(scheduler.phase(), Phase::Idle);
    }

    #[test]
    fn legal_chain_for_objective() {
        let mut scheduler = Scheduler::new();
        for phase in [
            Phase::Gathering,
            Phase::Normalizing,
            Phase::Batching,
            Phase::SolvingBatch,
            Phase::Validating,
            Phase::Writing,
            Phase::Batching,
            Phase::SolvingBatch,
            Phase::Validating,
            Phase::Writing,
            Phase::Finishing,
            Phase::Done,
        ] {
            scheduler.advance(phase).unwrap();
        }
        assert_eq!(scheduler.phase(), Phase::Done);
    }

    #[test]
    fn stage_requires_batching_and_records_workbench() {
        let mut scheduler = Scheduler::new();
        scheduler.advance(Phase::Gathering).unwrap();
        scheduler.advance(Phase::Normalizing).unwrap();
        // 还没到 Batching
        assert!(scheduler.stage("q1").is_err());

        scheduler.advance(Phase::Batching).unwrap();
        scheduler.stage("q1").unwrap();
        assert_eq!(scheduler.phase(), Phase::Staged);
        assert_eq!(scheduler.workbench().current(), Some("q1"));

        // 工作台未释放时不允许再装
        scheduler.advance(Phase::Solving).unwrap();
        scheduler.advance(Phase::Verifying).unwrap();
        scheduler.advance(Phase::Writing).unwrap();
        scheduler.advance(Phase::Batching).unwrap();
        assert!(scheduler.stage("q2").is_err());

        scheduler.release().unwrap();
        scheduler.stage("q2").unwrap();
    }
}
