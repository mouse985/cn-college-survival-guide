//! 回填适配
//!
//! 设计见 `docs/主控智能体-设计.md` 第 8 节。回填必须确定性：
//! - 按字段 / ref / 签名写入，不做语义改写；
//! - 写完回读比对（`readback_ok`）；
//! - 失败由调度层记录并跳过，不换通道、不改协议。
//!
//! 页面与接口的具体实现（`page` / `api`）在后续阶段接入本 trait。

#![allow(async_fn_in_trait)]

pub mod memory;

use std::path::PathBuf;

use crate::error::Result;

use super::ir::QuestionIR;

/// 做题智能体交回的答案
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    /// 答案正文（客观题是选项 id，主观题是正文）
    pub text: String,
    /// 附件产物路径（Word / 图片 / 源码包）
    pub artifacts: Vec<PathBuf>,
}

/// 一次回填的结果
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteReport {
    /// 写入是否成功
    pub ok: bool,
    /// 回读是否与写入一致
    pub readback_ok: bool,
    /// 失败原因或回读差异摘要
    pub detail: String,
}

/// 回填器
pub trait Sink {
    async fn write(&self, question: &QuestionIR, answer: &Answer) -> Result<WriteReport>;

    /// 题目被跳过：回填器可据此写入空答案，保证整卷结构完整
    async fn skip(&self, _question: &QuestionIR, _reason: &str) -> Result<()> {
        Ok(())
    }

    /// 全部题处理完后的收口动作
    ///
    /// 逐题提交的场景留空；整份 JSON 提交的场景（随堂练习）在这里提交。
    /// 有跳过题时是否提交由实现决定（随堂练习选择不自动提交）。
    async fn finish(&self) -> Result<()> {
        Ok(())
    }
}
