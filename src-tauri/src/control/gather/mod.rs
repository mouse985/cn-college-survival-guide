//! 采集适配
//!
//! 设计见 `docs/主控智能体-设计.md` 第 4 节。采集有全量与增量两种模式，
//! 但对调度层暴露的接口是同一条：**每次交出一道题，或明确说没有了**。
//!
//! 具体的接口采集（带限频）与 DOM 采集（瘦快照 + 整页一次抽取）在后续阶段
//! 通过本 trait 接入，本阶段只提供契约与内存实现（测试/回放用）。

#![allow(async_fn_in_trait)]

pub mod api;
pub mod dom;

use crate::error::Result;

use super::ir::QuestionIR;

/// 采集器
pub trait Gather {
    /// 取下一题；`None` 表示没有更多
    ///
    /// 增量模式下队列暂空不等同于结束：采集侧确认没有下一页/下一题时才返回 `None`。
    async fn next(&mut self) -> Result<Option<QuestionIR>>;
}

/// 内存采集器：按顺序交题，用于测试与回放
pub struct VecGather {
    items: std::vec::IntoIter<QuestionIR>,
}

impl VecGather {
    pub fn new(items: Vec<QuestionIR>) -> Self {
        Self {
            items: items.into_iter(),
        }
    }
}

impl Gather for VecGather {
    async fn next(&mut self) -> Result<Option<QuestionIR>> {
        Ok(self.items.next())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{Deliverable, QuestionKind};
    use crate::control::ir::{QuestionIR, QuestionMeta, SourceRef};

    fn ir(qid: &str) -> QuestionIR {
        QuestionIR {
            qid: qid.to_string(),
            index: 1,
            kind: QuestionKind::Short,
            deliverable: Deliverable::Text,
            stem: "题干".to_string(),
            stem_media: Vec::new(),
            options: Vec::new(),
            blanks: 0,
            starter: None,
            attachments: Vec::new(),
            source: SourceRef::Api {
                entry: "quiz".to_string(),
                path: "quizList[0]".to_string(),
            },
            confidence: 0.9,
            batchable: true,
            meta: QuestionMeta::default(),
        }
    }

    #[tokio::test]
    async fn yields_in_order_then_stops() {
        let mut gather = VecGather::new(vec![ir("q1"), ir("q2")]);
        assert_eq!(gather.next().await.unwrap().unwrap().qid, "q1");
        assert_eq!(gather.next().await.unwrap().unwrap().qid, "q2");
        assert!(gather.next().await.unwrap().is_none());
    }
}
