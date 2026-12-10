//! 批次策略
//!
//! 设计见 `docs/主控智能体-设计.md` 第 5 节：
//! - 单选 / 多选 / 判断：批量快车道（有限上下文内）；
//! - 填空：至多 5 题一批；
//! - 主观题（简答/计算/编程/论述等）：严格逐题，禁止批量。
//!
//! 这里的数值是**每批上限**，不是固定批大小：实际每批 1~上限，按剩余题数切分，
//! 不刻意凑满。上限取固定值（不做按 token 动态计算），保证同一份试卷两次运行
//! 切出相同批次，可回归、可对比。

use crate::agent::QuestionKind;

use super::ir::QuestionIR;

/// 题目的批次类别
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchClass {
    /// 客观题：选择 / 多选 / 判断，可批量
    Objective,
    /// 填空题：至多 5 题一批
    Blank,
    /// 主观题：逐题
    Subjective,
}

impl BatchClass {
    pub fn of(kind: QuestionKind) -> Self {
        match kind {
            QuestionKind::Single | QuestionKind::Multiple | QuestionKind::Judge => Self::Objective,
            QuestionKind::Blank => Self::Blank,
            _ => Self::Subjective,
        }
    }
}

/// 每批上限（不是固定批大小）
pub fn limit(kind: QuestionKind) -> usize {
    match kind {
        QuestionKind::Single => 20,
        QuestionKind::Multiple => 15,
        QuestionKind::Judge => 30,
        QuestionKind::Blank => 5,
        _ => 1,
    }
}

/// 一个批次：同题型、按顺序排列的题号
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch {
    pub id: String,
    pub kind: QuestionKind,
    pub qids: Vec<String>,
}

impl Batch {
    pub fn class(&self) -> BatchClass {
        BatchClass::of(self.kind)
    }

    pub fn size(&self) -> usize {
        self.qids.len()
    }
}

/// 全量规划：按题型分组（组内保持原顺序），组内按上限切批
///
/// `next_seq` 由调用方维护，保证跨多次调用批次 id 不重复。
pub fn plan(questions: &[QuestionIR], next_seq: &mut usize) -> Vec<Batch> {
    let mut groups: Vec<(QuestionKind, Vec<String>)> = Vec::new();
    for question in questions {
        match groups.iter_mut().find(|(kind, _)| *kind == question.kind) {
            Some((_, qids)) => qids.push(question.qid.clone()),
            None => groups.push((question.kind, vec![question.qid.clone()])),
        }
    }

    let mut batches = Vec::new();
    for (kind, qids) in groups {
        let cap = limit(kind);
        for chunk in qids.chunks(cap) {
            batches.push(Batch {
                id: format!("b{}", *next_seq),
                kind,
                qids: chunk.to_vec(),
            });
            *next_seq += 1;
        }
    }
    batches
}

/// 增量规划：只对「当前已经到手」的题切批
///
/// 接口逐题返回、页面「下一题」导航都走这里。队列空不代表结束，
/// 是否继续由采集侧决定。
pub fn plan_available(
    kind: QuestionKind,
    qids: &[String],
    next_seq: &mut usize,
) -> Vec<Batch> {
    let cap = limit(kind);
    qids.chunks(cap)
        .map(|chunk| {
            let batch = Batch {
                id: format!("b{}", *next_seq),
                kind,
                qids: chunk.to_vec(),
            };
            *next_seq += 1;
            batch
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Deliverable;
    use crate::control::ir::{QuestionIR, QuestionMeta, SourceRef};

    fn ir(qid: &str, no: usize, kind: QuestionKind) -> QuestionIR {
        QuestionIR {
            qid: qid.to_string(),
            index: no,
            kind,
            deliverable: Deliverable::Text,
            stem: "题干".to_string(),
            stem_media: Vec::new(),
            options: Vec::new(),
            blanks: if kind == QuestionKind::Blank { 1 } else { 0 },
            starter: None,
            attachments: Vec::new(),
            source: SourceRef::Api {
                entry: "quiz".to_string(),
                path: format!("quizList[{no}]"),
            },
            confidence: 0.9,
            batchable: true,
            meta: QuestionMeta::default(),
        }
    }

    #[test]
    fn upper_limit_is_ceiling_not_fixed_size() {
        // 3 道单选题就是 3 题一批，不补齐到 20
        let questions = vec![
            ir("q1", 1, QuestionKind::Single),
            ir("q2", 2, QuestionKind::Single),
            ir("q3", 3, QuestionKind::Single),
        ];
        let mut seq = 1;
        let batches = plan(&questions, &mut seq);
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].size(), 3);
        assert_eq!(batches[0].qids, vec!["q1", "q2", "q3"]);
    }

    #[test]
    fn split_when_over_limit() {
        let questions: Vec<QuestionIR> = (1..=25)
            .map(|i| ir(&format!("q{i}"), i, QuestionKind::Single))
            .collect();
        let mut seq = 1;
        let batches = plan(&questions, &mut seq);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].size(), 20);
        assert_eq!(batches[1].size(), 5);
        assert_eq!(seq, 3);
    }

    #[test]
    fn blank_batches_are_five_at_most() {
        let questions: Vec<QuestionIR> = (1..=6)
            .map(|i| ir(&format!("q{i}"), i, QuestionKind::Blank))
            .collect();
        let mut seq = 1;
        let batches = plan(&questions, &mut seq);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].size(), 5);
        assert_eq!(batches[1].size(), 1);
    }

    #[test]
    fn subjective_is_always_single() {
        let questions: Vec<QuestionIR> = (1..=4)
            .map(|i| ir(&format!("q{i}"), i, QuestionKind::Short))
            .collect();
        let mut seq = 1;
        let batches = plan(&questions, &mut seq);
        assert_eq!(batches.len(), 4);
        assert!(batches.iter().all(|batch| batch.size() == 1));
        assert!(batches
            .iter()
            .all(|batch| batch.class() == BatchClass::Subjective));
    }

    #[test]
    fn groups_by_kind_and_keeps_order_within_group() {
        let questions = vec![
            ir("a1", 1, QuestionKind::Single),
            ir("b1", 2, QuestionKind::Short),
            ir("a2", 3, QuestionKind::Single),
            ir("a3", 4, QuestionKind::Single),
        ];
        let mut seq = 1;
        let batches = plan(&questions, &mut seq);
        assert_eq!(batches.len(), 2);
        // 单选题归到同一批，组内保持原顺序
        assert_eq!(batches[0].kind, QuestionKind::Single);
        assert_eq!(batches[0].qids, vec!["a1", "a2", "a3"]);
        // 主观题单独一批
        assert_eq!(batches[1].kind, QuestionKind::Short);
        assert_eq!(batches[1].qids, vec!["b1"]);
    }

    #[test]
    fn incremental_planning_respects_limit() {
        let qids: Vec<String> = (1..=6).map(|i| format!("q{i}")).collect();
        let mut seq = 10;
        let batches = plan_available(QuestionKind::Multiple, &qids, &mut seq);
        assert_eq!(batches.len(), 1); // 6 < 15
        assert_eq!(batches[0].size(), 6);
        assert_eq!(batches[0].id, "b10");
        assert_eq!(seq, 11);
    }

    #[test]
    fn classes_match_design() {
        assert_eq!(BatchClass::of(QuestionKind::Single), BatchClass::Objective);
        assert_eq!(BatchClass::of(QuestionKind::Multiple), BatchClass::Objective);
        assert_eq!(BatchClass::of(QuestionKind::Judge), BatchClass::Objective);
        assert_eq!(BatchClass::of(QuestionKind::Blank), BatchClass::Blank);
        assert_eq!(BatchClass::of(QuestionKind::Essay), BatchClass::Subjective);
        assert_eq!(BatchClass::of(QuestionKind::Code), BatchClass::Subjective);
    }
}
