//! 内存回填器：自检与回放用
//!
//! 记录每次写入，便于断言「哪些题被回填、回填内容是什么」。它不接任何平台
//! 协议，只用于验证调度链路，生产回填仍由页面/接口适配器实现。

#![allow(async_fn_in_trait)]

use std::sync::Mutex;

use crate::error::Result;

use super::super::ir::QuestionIR;
use super::{Answer, Sink, WriteReport};

/// 一次写入记录
#[derive(Clone, Debug)]
pub struct RecordedWrite {
    pub qid: String,
    pub answer: Answer,
    pub report: WriteReport,
}

/// 内存回填器
#[derive(Default)]
pub struct MemorySink {
    writes: Mutex<Vec<RecordedWrite>>,
}

impl MemorySink {
    pub fn new() -> Self {
        Self::default()
    }

    /// 取出全部写入记录（清空）
    pub fn take(&self) -> Vec<RecordedWrite> {
        let mut guard = self.writes.lock().unwrap_or_else(|err| err.into_inner());
        std::mem::take(&mut *guard)
    }
}

impl Sink for MemorySink {
    async fn write(&self, question: &QuestionIR, answer: &Answer) -> Result<WriteReport> {
        let report = WriteReport {
            ok: true,
            readback_ok: true,
            detail: String::new(),
        };
        let mut guard = self.writes.lock().unwrap_or_else(|err| err.into_inner());
        guard.push(RecordedWrite {
            qid: question.qid.clone(),
            answer: answer.clone(),
            report: report.clone(),
        });
        Ok(report)
    }
}
