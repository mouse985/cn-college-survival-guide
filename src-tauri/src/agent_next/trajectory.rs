//! 阶段 0：轨迹事件流
//!
//! 每题一份 `task_dir/trajectory.jsonl`，一行一个事件，只追加不修改。
//! 它与 `diag` 日志分工：`diag` 给人看，轨迹给评测脚本算指标
//! （轮数、空转、工具失败、验证结果、最终形态）。
//!
//! 写入是尽力而为：磁盘满、目录只读都不应该让一道题失败，失败只记一条 diag。

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{Value, json};

use crate::agent::{Artifact, Deliverable};

pub struct Trajectory {
    path: PathBuf,
    qid: String,
    deliverable: &'static str,
    started: Instant,
}

impl Trajectory {
    pub fn open(task_dir: &Path, qid: &str, deliverable: Deliverable) -> Self {
        let path = task_dir.join("trajectory.jsonl");
        // 同一题重做会复用目录：先清掉上一份轨迹，避免指标被两次作答混在一起
        let _ = std::fs::remove_file(&path);
        Self {
            path,
            qid: qid.to_string(),
            deliverable: deliverable.label(),
            started: Instant::now(),
        }
    }

    fn write(&self, mut value: Value) {
        let Some(map) = value.as_object_mut() else {
            return;
        };
        map.insert("v".to_string(), json!(1));
        map.insert("qid".to_string(), json!(self.qid));
        map.insert("deliverable".to_string(), json!(self.deliverable));
        map.insert(
            "t_ms".to_string(),
            json!(self.started.elapsed().as_millis() as u64),
        );
        let line = value.to_string();
        let result = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut file| writeln!(file, "{line}"));
        if let Err(e) = result {
            crate::diag::log(
                "agent_next",
                &format!("轨迹写入失败（不影响作答）: {} {e}", self.path.display()),
            );
        }
    }

    /// 一轮模型调用
    pub fn model(
        &self,
        step: usize,
        level: &str,
        tool_calls: usize,
        content_chars: usize,
        truncated: bool,
        elapsed_ms: u128,
    ) {
        self.write(json!({
            "kind": "model",
            "step": step,
            "level": level,
            "tool_calls": tool_calls,
            "content_chars": content_chars,
            "truncated": truncated,
            "elapsed_ms": elapsed_ms as u64,
        }));
    }

    /// 一次工具调用
    ///
    /// `productive` 是空转判定的结果：这次调用有没有改变工作区或产出新输出。
    /// M4 的「空转轮占比」指标直接数它。
    pub fn tool(
        &self,
        step: usize,
        name: &str,
        args_bytes: usize,
        ok: bool,
        productive: bool,
        elapsed_ms: u128,
        artifacts: &[Artifact],
    ) {
        let paths: Vec<String> = artifacts
            .iter()
            .map(|item| item.path.to_string_lossy().to_string())
            .collect();
        self.write(json!({
            "kind": "tool",
            "step": step,
            "tool": name,
            "args_bytes": args_bytes,
            "ok": ok,
            "productive": productive,
            "elapsed_ms": elapsed_ms as u64,
            "artifacts": paths,
        }));
    }

    /// 工具失败或调用被拒的原因
    ///
    /// 与 `tool` 事件分开：成功链路保持一行一个结果，失败原因单独一行，
    /// 诊断卡才能回答「这一步为什么没执行」。
    pub fn tool_error(&self, step: usize, name: &str, error: &str) {
        let snippet: String = error.chars().take(300).collect();
        self.write(json!({
            "kind": "tool_error",
            "step": step,
            "tool": name,
            "error": snippet,
        }));
    }

    /// 系统提示注入（收口 / 最后一轮 / 工具关闭 / 返工）
    pub fn notice(&self, step: usize, code: &str) {
        self.write(json!({"kind": "notice", "step": step, "code": code}));
    }

    /// 验证结果
    pub fn verify(&self, stage: &str, ok: bool, reason: &str) {
        self.write(json!({
            "kind": "verify",
            "stage": stage,
            "ok": ok,
            "reason": reason,
        }));
    }

    /// 单题诊断摘要：M7 的「诊断卡」就是这一行
    pub fn summary(
        &self,
        steps: usize,
        tool_calls: usize,
        failures: usize,
        final_kind: Option<&str>,
        exit: &str,
    ) {
        self.write(json!({
            "kind": "summary",
            "steps": steps,
            "tool_calls": tool_calls,
            "failures": failures,
            "final_kind": final_kind,
            "exit": exit,
            "wall_ms": self.started.elapsed().as_millis() as u64,
        }));
    }
}
