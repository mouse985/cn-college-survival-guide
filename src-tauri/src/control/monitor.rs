//! 监控：事件、进度载荷与观测节点
//!
//! 设计见 `docs/主控智能体-设计.md` 第 7 节。所有观测点统一 `[control]` 前缀，
//! 编号 O1~O7，便于在 `study_diag.log` 里直接过滤定位：
//!
//! | 编号 | 节点 | 排查 |
//! |---|---|---|
//! | O1 | 采集开始/结束 | 取题是否完整 |
//! | O2 | 单题抽取 | 抽取是否错 |
//! | O3 | 批次划分 | 批次是否过大 |
//! | O4 | 作答开始/结束 | 哪题慢、哪题失败 |
//! | O5 | 回填 | 写没写对 |
//! | O6 | 跳过 | 为什么少交 |
//! | O7 | 收卷 | 整卷健康度 |

use crate::diag;

/// 主控事件
#[derive(Clone, Debug)]
pub enum ControlEvent {
    GatherStart {
        entry: String,
        mode: String,
    },
    GatherItem {
        qid: String,
        kind: String,
        confidence: f32,
        elapsed_ms: u64,
    },
    GatherEnd {
        count: usize,
        elapsed_ms: u64,
    },

    BatchPlan {
        batch_id: String,
        kind: String,
        size: usize,
    },
    SolveStart {
        target: String,
        kind: String,
    },
    ModelTurn {
        step: usize,
        elapsed_ms: u64,
    },
    ToolCall {
        step: usize,
        name: String,
        ok: bool,
        elapsed_ms: u64,
        artifacts: usize,
    },
    SolveEnd {
        target: String,
        exit: String,
        elapsed_ms: u64,
        answer_chars: usize,
        /// 本批包含的题数（逐题作答时为 1）
        questions: usize,
    },

    WriteStart {
        qid: String,
        target: String,
    },
    WriteEnd {
        qid: String,
        ok: bool,
        readback_ok: bool,
        elapsed_ms: u64,
    },
    Skip {
        qid: String,
        reason: String,
    },

    Finish {
        total: usize,
        ok: usize,
        skipped: usize,
        elapsed_ms: u64,
    },
}

/// 推到前端 UI 的进度载荷
///
/// 只含数量、序号、耗时、阶段与原因摘要，**不含题干正文与答案**。
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct ProgressPayload {
    pub paper_id: String,
    pub entry: String,
    pub phase: String,
    pub done: usize,
    pub total: Option<usize>,
    pub current: String,
    pub kind: String,
    pub elapsed_ms: u64,
    pub ok: usize,
    pub skipped: usize,
    pub last_reason: String,
}

/// 整卷汇总
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunSummary {
    pub total: usize,
    pub ok: usize,
    pub skipped: usize,
    pub elapsed_ms: u64,
}

/// 进度出口：桌面端接 Tauri event，安卓端写共享状态
pub trait ProgressEmitter: Send + Sync {
    fn emit(&self, payload: ProgressPayload);
}

/// 默认不推送
pub struct NoopEmitter;

impl ProgressEmitter for NoopEmitter {
    fn emit(&self, _payload: ProgressPayload) {}
}

/// 一次任务的监控器
pub struct Monitor {
    paper_id: String,
    entry: String,
    phase: String,
    total: Option<usize>,
    done: usize,
    ok: usize,
    skipped: usize,
    current: String,
    kind: String,
    last_reason: String,
    started_ms: i64,
    last_emit_ms: i64,
    /// 状态是否变化，变化必须立即推送
    changed: bool,
    closed: bool,
}

impl Monitor {
    pub fn new(paper_id: impl Into<String>, entry: impl Into<String>, total: Option<usize>) -> Self {
        let now = diag::now_ms();
        Self {
            paper_id: paper_id.into(),
            entry: entry.into(),
            phase: "idle".to_string(),
            total,
            done: 0,
            ok: 0,
            skipped: 0,
            current: String::new(),
            kind: String::new(),
            last_reason: String::new(),
            started_ms: now,
            last_emit_ms: now,
            changed: true,
            closed: false,
        }
    }

    pub fn closed(&self) -> bool {
        self.closed
    }

    /// 记录一个事件：更新状态并写观测节点日志
    pub fn apply(&mut self, event: ControlEvent) {
        match event {
            ControlEvent::GatherStart { entry, mode } => {
                self.entry = entry.clone();
                self.phase = "gathering".to_string();
                self.changed = true;
                diag::log("control", &format!("O1 entry={entry} mode={mode} start"));
            }
            ControlEvent::GatherItem {
                qid,
                kind,
                confidence,
                elapsed_ms,
            } => {
                self.current = qid.clone();
                self.kind = kind.clone();
                self.changed = true;
                diag::log(
                    "control",
                    &format!(
                        "O2 q={qid} kind={kind} confidence={confidence:.2} elapsed={}",
                        secs(elapsed_ms)
                    ),
                );
            }
            ControlEvent::GatherEnd { count, elapsed_ms } => {
                self.total = Some(count);
                self.phase = "normalizing".to_string();
                self.changed = true;
                diag::log(
                    "control",
                    &format!("O1 count={count} elapsed={}", secs(elapsed_ms)),
                );
            }
            ControlEvent::BatchPlan {
                batch_id,
                kind,
                size,
            } => {
                self.phase = "solving".to_string();
                self.current = batch_id.clone();
                self.kind = kind.clone();
                self.changed = true;
                diag::log(
                    "control",
                    &format!("O3 batch={batch_id} kind={kind} size={size}"),
                );
            }
            ControlEvent::SolveStart { target, kind } => {
                self.phase = "solving".to_string();
                self.current = target;
                self.kind = kind;
                self.changed = true;
            }
            ControlEvent::ModelTurn { .. } | ControlEvent::ToolCall { .. } => {
                // 逐轮/逐工具的细粒度事件只用于实时展示，不改变整卷进度，
                // 也不写日志（否则一道长题会把日志刷满）
            }
            ControlEvent::SolveEnd {
                target,
                exit,
                elapsed_ms,
                answer_chars,
                questions,
            } => {
                diag::log(
                    "control",
                    &format!(
                        "O4 target={target} exit={exit} elapsed={} answers={questions} chars={answer_chars}",
                        secs(elapsed_ms)
                    ),
                );
                self.changed = true;
            }
            ControlEvent::WriteStart { qid, target } => {
                self.phase = "writing".to_string();
                self.current = qid;
                self.kind = target;
                self.changed = true;
            }
            ControlEvent::WriteEnd {
                qid,
                ok,
                readback_ok,
                elapsed_ms,
            } => {
                diag::log(
                    "control",
                    &format!(
                        "O5 q={qid} ok={ok} readback={readback_ok} elapsed={}",
                        secs(elapsed_ms)
                    ),
                );
                if ok && readback_ok {
                    self.ok += 1;
                    self.done += 1;
                }
                self.changed = true;
            }
            ControlEvent::Skip { qid, reason } => {
                diag::log("control", &format!("O6 q={qid} reason={reason}"));
                self.skipped += 1;
                self.done += 1;
                self.last_reason = reason;
                self.changed = true;
            }
            ControlEvent::Finish {
                total,
                ok,
                skipped,
                elapsed_ms,
            } => {
                self.total = Some(total);
                self.ok = ok;
                self.skipped = skipped;
                self.done = ok + skipped;
                self.phase = "done".to_string();
                self.closed = true;
                self.changed = true;
                diag::log(
                    "control",
                    &format!(
                        "O7 total={total} ok={ok} skipped={skipped} elapsed={}",
                        secs(elapsed_ms)
                    ),
                );
            }
        }
    }

    /// 当前进度
    pub fn progress(&self) -> ProgressPayload {
        self.progress_at(diag::now_ms())
    }

    fn progress_at(&self, now_ms: i64) -> ProgressPayload {
        ProgressPayload {
            paper_id: self.paper_id.clone(),
            entry: self.entry.clone(),
            phase: self.phase.clone(),
            done: self.done,
            total: self.total,
            current: self.current.clone(),
            kind: self.kind.clone(),
            elapsed_ms: now_ms.saturating_sub(self.started_ms).max(0) as u64,
            ok: self.ok,
            skipped: self.skipped,
            last_reason: self.last_reason.clone(),
        }
    }

    /// 是否该推送一次进度
    ///
    /// 规则：状态变化立即推；同状态每 ≥200ms 合并一次。返回 `Some` 时调用方
    /// 应把载荷发给前端（桌面走 Tauri event，安卓走共享状态）。
    pub fn emit_due(&mut self, now_ms: i64) -> Option<ProgressPayload> {
        let due = self.changed || now_ms.saturating_sub(self.last_emit_ms) >= 200;
        if !due {
            return None;
        }
        self.changed = false;
        self.last_emit_ms = now_ms;
        Some(self.progress_at(now_ms))
    }

    /// 整卷汇总
    pub fn summary(&self) -> RunSummary {
        RunSummary {
            total: self.total.unwrap_or(self.done),
            ok: self.ok,
            skipped: self.skipped,
            elapsed_ms: diag::now_ms().saturating_sub(self.started_ms).max(0) as u64,
        }
    }
}

fn secs(ms: u64) -> String {
    format!("{:.1}s", ms as f64 / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_reasons_are_tracked() {
        let mut monitor = Monitor::new("paper-1", "quiz", None);
        monitor.apply(ControlEvent::GatherStart {
            entry: "quiz".to_string(),
            mode: "full".to_string(),
        });
        monitor.apply(ControlEvent::GatherEnd {
            count: 3,
            elapsed_ms: 400,
        });
        monitor.apply(ControlEvent::BatchPlan {
            batch_id: "b1".to_string(),
            kind: "single".to_string(),
            size: 3,
        });
        monitor.apply(ControlEvent::SolveEnd {
            target: "b1".to_string(),
            exit: "ok".to_string(),
            elapsed_ms: 6_100,
            answer_chars: 12,
            questions: 3,
        });
        monitor.apply(ControlEvent::WriteEnd {
            qid: "q1".to_string(),
            ok: true,
            readback_ok: true,
            elapsed_ms: 20,
        });
        monitor.apply(ControlEvent::Skip {
            qid: "q2".to_string(),
            reason: "选项缺失".to_string(),
        });

        let progress = monitor.progress();
        assert_eq!(progress.total, Some(3));
        assert_eq!(progress.ok, 1);
        assert_eq!(progress.skipped, 1);
        assert_eq!(progress.done, 2);
        assert_eq!(progress.last_reason, "选项缺失");
        assert_eq!(progress.phase, "solving");
    }

    #[test]
    fn failed_write_does_not_count_as_done_until_skipped() {
        let mut monitor = Monitor::new("p", "quiz", Some(1));
        monitor.apply(ControlEvent::WriteEnd {
            qid: "q1".to_string(),
            ok: false,
            readback_ok: false,
            elapsed_ms: 5,
        });
        assert_eq!(monitor.progress().done, 0);
        assert_eq!(monitor.progress().ok, 0);
        monitor.apply(ControlEvent::Skip {
            qid: "q1".to_string(),
            reason: "回读不一致".to_string(),
        });
        assert_eq!(monitor.progress().done, 1);
        assert_eq!(monitor.progress().skipped, 1);
    }

    #[test]
    fn emit_is_throttled_but_change_is_immediate() {
        let mut monitor = Monitor::new("p", "quiz", Some(5));
        // 初始状态视为变化，立即推
        assert!(monitor.emit_due(1_000).is_some());
        // 同状态未到 200ms，不推
        assert!(monitor.emit_due(1_100).is_none());
        // 满 200ms，合并推一次
        assert!(monitor.emit_due(1_200).is_some());
        // 状态变化，立即推
        monitor.apply(ControlEvent::Skip {
            qid: "q1".to_string(),
            reason: "空题".to_string(),
        });
        assert!(monitor.emit_due(1_201).is_some());
    }

    #[test]
    fn finish_closes_and_overrides_counts() {
        let mut monitor = Monitor::new("p", "quiz", None);
        monitor.apply(ControlEvent::Finish {
            total: 20,
            ok: 19,
            skipped: 1,
            elapsed_ms: 42_000,
        });
        assert!(monitor.closed());
        let summary = monitor.summary();
        assert_eq!(summary.total, 20);
        assert_eq!(summary.ok, 19);
        assert_eq!(summary.skipped, 1);
        let progress = monitor.progress();
        assert_eq!(progress.phase, "done");
        assert_eq!(progress.done, 20);
    }
}
