//! M4 / M6：主循环、里程碑与 deadline
//!
//! 与旧循环的三个差异：
//! 1. **轮数只做硬上限**：8 / 16 / 28 按交付形态给，进度由「里程碑」和「空转」控制；
//! 2. **deadline 驱动**：剩多少时间决定还能不能探索，到期直接中止（计划 D1 取 A：不交半成品）；
//! 3. **验证只做一次**：结构检查 + 一次检查回合；复核失败按已有正文交，不升级成整题失败。
//!
//! 循环本身仍然是「模型 → 工具 → 回填」的回合制，不引入状态图：
//! 答题任务的流程是稳定的，可恢复与人工介入换不来交付效率。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::agent::{AgentAnswer, Artifact, ArtifactKind, Deliverable, ToolOutcome};
use crate::ai_store::ThinkingLevel;
use crate::api::deepseek::ChatTurn;
use crate::error::{AppError, Result};
use crate::models::StudentProfile;

use super::context::{self, ProgressNotes};
use super::progress::{AgentEvent, NoopSink, ProgressSink};
use super::report;
use super::solver::Solver;
use super::tooling::{self, ToolHost};
use super::trajectory::Trajectory;
use super::verify;
use super::{echo, prompt, sanitize};

/// 普通题的轮数硬上限
const MAX_STEPS_PLAIN: usize = 8;
/// 文档类交付物的轮数硬上限
const MAX_STEPS_DOC: usize = 16;
/// 代码工程题的轮数硬上限
const MAX_STEPS_PROJECT: usize = 28;

/// 连续多少次工具失败后收掉工具
const MAX_TOOL_FAILURES: usize = 2;
/// 连续多少次「成功但没有任何增量」后收掉工具
///
/// 与失败分开计：工具成功但只是重复 describe、重复 print，同样在烧轮数，
/// 这种情况失败计数永远到不了上限。
const MAX_IDLE: usize = 2;
/// 输出被长度上限截断后，最多要求压缩重写几次
const MAX_TRUNCATE_RETRIES: usize = 2;
/// 交付不合格时最多返工几次
const MAX_REWORK: usize = 1;

/// 单个工具调用的硬上限
const TOOL_TIMEOUT: Duration = Duration::from_secs(320);

/// 本题最多允许多少轮工具调用（提示词里的数字直接取这里）
pub fn budget(deliverable: Deliverable) -> usize {
    match deliverable {
        Deliverable::Text | Deliverable::Image | Deliverable::CodeRun | Deliverable::Source => {
            MAX_STEPS_PLAIN
        }
        Deliverable::Project => MAX_STEPS_PROJECT,
        Deliverable::Document
        | Deliverable::DocumentWithImage
        | Deliverable::DocumentCode => MAX_STEPS_DOC,
    }
}

/// 本题墙钟上限
///
/// 数值是首版估计，按考评计划 M6 的规则：先用它拿基线，再按 P95 调整。
/// 与单轮超时解耦：单轮超时保底，deadline 保整体，避免「每轮都没超时、整题却跑了半小时」。
pub fn deadline(deliverable: Deliverable) -> Duration {
    match deliverable {
        Deliverable::Source => Duration::from_secs(180),
        Deliverable::Text => Duration::from_secs(240),
        // 文档题单轮模型耗时实测可达 175s（正文长、一次成型），420s 只剩不到
        // 两个完整轮次的余量，按基线提到 600s；图片/代码题单轮短，维持 420s。
        Deliverable::Document => Duration::from_secs(600),
        Deliverable::Image | Deliverable::CodeRun => Duration::from_secs(420),
        Deliverable::DocumentWithImage => Duration::from_secs(600),
        Deliverable::DocumentCode => Duration::from_secs(720),
        Deliverable::Project => Duration::from_secs(1200),
    }
}

/// 单轮模型调用的硬上限，按思考档位联动
fn model_timeout(level: ThinkingLevel) -> Duration {
    match level {
        ThinkingLevel::Off => Duration::from_secs(90),
        ThinkingLevel::Low => Duration::from_secs(150),
        ThinkingLevel::Medium | ThinkingLevel::High => Duration::from_secs(240),
    }
}

/// 还剩多少轮时开始催收口
fn finalize_reserve(deliverable: Deliverable) -> usize {
    match deliverable {
        Deliverable::Text | Deliverable::Image | Deliverable::CodeRun | Deliverable::Source => 3,
        Deliverable::Project => 6,
        Deliverable::Document | Deliverable::DocumentWithImage | Deliverable::DocumentCode => 5,
    }
}

/// 代码符号密集的简单题降档；只降不升
fn thinking_for_question(base: ThinkingLevel, text: &str) -> ThinkingLevel {
    if base == ThinkingLevel::Off {
        return base;
    }
    let mut chars = 0usize;
    let mut symbols = 0usize;
    for ch in text.chars().filter(|c| !c.is_whitespace()) {
        chars += 1;
        if matches!(
            ch,
            '{' | '}'
                | '['
                | ']'
                | '('
                | ')'
                | ';'
                | '='
                | '<'
                | '>'
                | '+'
                | '-'
                | '*'
                | '/'
                | '%'
                | '!'
                | '&'
                | '|'
                | ':'
                | '"'
                | '\''
                | '#'
        ) {
            symbols += 1;
        }
    }
    if chars >= 40 && symbols * 100 >= chars * 12 {
        ThinkingLevel::Low
    } else {
        base
    }
}

/// 跑一题主观题
///
/// `task_dir` 是本题独占的产物目录；本函数不读全局状态，可在评测里反复调用。
pub async fn run<S: Solver, T: ToolHost>(
    solver: &S,
    tools: &T,
    content: Value,
    deliverable: Deliverable,
    judge: &str,
    student: &StudentProfile,
    task_dir: &Path,
    qid: &str,
) -> Result<AgentAnswer> {
    run_with(
        solver,
        tools,
        content,
        deliverable,
        judge,
        student,
        task_dir,
        qid,
        &NoopSink,
        None,
    )
    .await
}

/// 带观测与取消的版本
///
/// `sink` 在每个模型回合、每次工具调用、每次结构验证后收到事件；
/// `cancel` 由主控持有，置位后循环在下一轮顶部退出（不提交半成品）。
pub async fn run_with<S: Solver, T: ToolHost>(
    solver: &S,
    tools: &T,
    content: Value,
    deliverable: Deliverable,
    judge: &str,
    student: &StudentProfile,
    task_dir: &Path,
    qid: &str,
    sink: &dyn ProgressSink,
    cancel: Option<&AtomicBool>,
) -> Result<AgentAnswer> {
    let started = Instant::now();
    let deadline_at = started + deadline(deliverable);
    let traj = Trajectory::open(task_dir, qid, deliverable);

    let base = thinking_for_question(solver.thinking_level(), &content_text(&content));
    let mut level = match (deliverable, base) {
        (Deliverable::Project, ThinkingLevel::High | ThinkingLevel::Medium) => ThinkingLevel::Low,
        _ => base,
    };

    // 工具面不按交付形态裁剪：模型根据「本题要交什么」自己选工具。
    // 题目类型只影响收口目标（最终产物），不影响它能用哪些工具。
    let mut base_definitions = tools.definitions();
    if !tooling::web_wanted(&content_text(&content)) {
        base_definitions.retain(|def| !tooling::is_web_definition(def));
    }

    let mut messages = vec![
        json!({
            "role": "system",
            "content": prompt::system_prompt(
                deliverable,
                judge,
                student,
                crate::runtime::current(),
                budget(deliverable),
            )?,
        }),
        json!({"role": "user", "content": content}),
    ];

    let final_kind = verify::final_kind(deliverable);
    let max_steps = budget(deliverable);
    // 单题工具调用总熔断：不按工具限次，只在模型失控时兜底。
    // 正常题目的工具调用数远小于这个量级（真实主考 8 题合计 33 次）。
    let tool_fuse = max_steps * 4;

    let mut artifacts: Vec<Artifact> = Vec::new();
    let mut artifact_ready = false;
    let mut closed_notice_sent = false;
    let mut finalize_sent = false;
    let mut last_round_sent = false;
    let mut seen_calls: HashSet<String> = HashSet::new();
    let mut tool_failures = 0usize;
    let mut last_tool_error: Option<String> = None;
    let mut truncate_retries = 0usize;
    let mut rework_retries = 0usize;
    let mut stagnant = 0usize;
    // 空转计数：工具成功但没有产生任何增量
    let mut idle = 0usize;
    // 工具调用总熔断是否已触发
    let mut fuse_blown = false;
    // 每个工具已经调用了多少次：到上限就从 tools 定义里摘掉
    let mut usage: HashMap<String, usize> = HashMap::new();
    // 出现过的 stdout 行与产物路径：判断「这次有没有新东西」
    let mut seen_lines: HashSet<String> = HashSet::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();
    let mut notes = ProgressNotes::new();
    let mut stats = Stats::default();

    for step in 0..max_steps {
        let remaining_steps = max_steps - step;
        // 主控叫停：置位后不提交半成品，直接以可归因的错误结束
        if cancel.map(|flag| flag.load(Ordering::Relaxed)).unwrap_or(false) {
            traj.notice(step + 1, "cancelled");
            traj.summary(
                stats.steps,
                stats.tool_calls,
                stats.failures,
                final_kind.map(|kind| kind.label()),
                report::EXIT_CANCELLED,
            );
            return Err(AppError::Api("主控已取消本题".to_string()));
        }
        if Instant::now() >= deadline_at {
            traj.notice(step + 1, "deadline");
            traj.summary(
                stats.steps,
                stats.tool_calls,
                stats.failures,
                final_kind.map(|kind| kind.label()),
                report::EXIT_TIMEOUT,
            );
            return Err(AppError::Api(format!(
                "本题超过 {} 秒时间上限，已中止（不提交半成品）",
                deadline(deliverable).as_secs()
            )));
        }

        let idle_closed = idle >= MAX_IDLE;
        let tools_closed =
            artifact_ready || tool_failures >= MAX_TOOL_FAILURES || idle_closed || fuse_blown;
        // 每回合重建工具表：次数用完的工具不再发给模型，它就没机会继续选
        let mut active_defs: Vec<Value> = Vec::new();
        if !tools_closed {
            active_defs = base_definitions
                .iter()
                .filter(|def| definition_allowed(def, &usage))
                .cloned()
                .collect();
        }
        // 执行层白名单：网关会透传模型自己编的工具名（真机见到 document 题调 run_python），
        // 不校验就等于「没发给它的工具也能跑」。
        let offered: HashSet<String> = active_defs
            .iter()
            .filter_map(|def| {
                def.pointer("/function/name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect();
        let active: Option<&[Value]> = if active_defs.is_empty() {
            None
        } else {
            Some(active_defs.as_slice())
        };
        if tools_closed && !closed_notice_sent {
            let text = if artifact_ready {
                artifact_done_notice(deliverable)
            } else if fuse_blown {
                "本题工具调用次数已达上限，停止调用工具。用已经拿到的结果直接作答；确实缺数据就说明缺什么。"
            } else if idle_closed {
                "你连续多次调用了工具，但工作区和输出都没有任何新内容。不要再调用任何工具，\
                 用已经拿到的结果直接作答；确实缺数据就说明缺什么。"
            } else {
                "工具已经连续多次失败，不要再调用任何工具。请用题面已知信息直接作答；确实需要数据才能完成时，明确说明缺少什么。"
            };
            messages.push(json!({"role": "system", "content": text}));
            traj.notice(
                step + 1,
                if idle_closed { "idle_closed" } else { "tools_closed" },
            );
            closed_notice_sent = true;
        }

        // 收口提醒：轮数见底或时间见底都算
        let remaining = deadline_at.saturating_duration_since(Instant::now());
        let tight = remaining_steps <= finalize_reserve(deliverable)
            || remaining.as_secs_f64() < deadline(deliverable).as_secs_f64() * 0.3;
        if final_kind.is_some() && !artifact_ready && !finalize_sent && tight && remaining_steps > 1 {
            messages.push(json!({
                "role": "system",
                "content": format!(
                    "只剩 {remaining_steps} 轮工具调用。立刻停止探索数据，不要再跑新的核对脚本。\
                     {}\
                     这一轮就要开始产出，不要在参数里写大段新分析。",
                    missing_artifact_instruction(deliverable)
                )
            }));
            traj.notice(step + 1, "finalize");
            finalize_sent = true;
        }
        if final_kind.is_some() && !artifact_ready && !last_round_sent && remaining_steps <= 2 {
            messages.push(json!({
                "role": "system",
                "content": "这是最后一轮：必须立刻调用最终工具生成附件，任何其它调用都会让本题失败。"
            }));
            traj.notice(step + 1, "last_round");
            last_round_sent = true;
        }

        // 发请求前的压缩：笔记固定一条，旧回执截断
        notes.inject(&mut messages);
        context::shrink(&mut messages, level);

        let model_started = Instant::now();
        // 流式回调只做展示，不参与判定：模型这次到底给没给答案，仍以完整 ChatTurn 为准。
        // 思考与正文分开送：reasoning_content 是模型「怎么想」的唯一可见证据，
        // 过去只累积不回传，悬浮窗就只能干等。
        let mut on_delta = |kind: crate::api::deepseek::StreamKind, text: &str| {
            let event = match kind {
                crate::api::deepseek::StreamKind::Content => AgentEvent::Token {
                    text: text.to_string(),
                },
                crate::api::deepseek::StreamKind::Reasoning => AgentEvent::Think {
                    text: text.to_string(),
                },
            };
            sink.on(event)
        };
        let turn = match tokio::time::timeout(
            model_timeout(level),
            solver.chat_messages_stream_with(&messages, active, level, &mut on_delta),
        )
        .await
        {
            Ok(Ok(turn)) => turn,
            Ok(Err(e)) => {
                traj.summary(
                    stats.steps,
                    stats.tool_calls,
                    stats.failures,
                    final_kind.map(|kind| kind.label()),
                    report::EXIT_MODEL_FAIL,
                );
                if artifact_ready {
                    return Ok(AgentAnswer {
                        text: fallback_text(deliverable),
                        artifacts,
                        deliverable,
                    });
                }
                return Err(e);
            }
            Err(_) => {
                traj.summary(
                    stats.steps,
                    stats.tool_calls,
                    stats.failures,
                    final_kind.map(|kind| kind.label()),
                    report::EXIT_TIMEOUT,
                );
                if artifact_ready {
                    return Ok(AgentAnswer {
                        text: fallback_text(deliverable),
                        artifacts,
                        deliverable,
                    });
                }
                return Err(AppError::Api(format!(
                    "模型调用超过 {} 秒，未返回结果",
                    model_timeout(level).as_secs()
                )));
            }
        };
        stats.steps += 1;
        let model_elapsed = model_started.elapsed().as_millis();
        traj.model(
            step + 1,
            &format!("{level:?}"),
            turn.tool_calls.len(),
            turn.content.chars().count(),
            turn.truncated,
            model_elapsed,
        );
        sink.on(AgentEvent::ModelTurn {
            step: step + 1,
            elapsed_ms: model_elapsed as u64,
        });

        // 思考把输出预算吃光：关档并保持到本题结束（服务端要求历史回传 reasoning_content）
        if turn.truncated && turn.tool_calls.is_empty() && turn.content.trim().is_empty() {
            truncate_retries += 1;
            if truncate_retries > MAX_TRUNCATE_RETRIES {
                traj.summary(
                    stats.steps,
                    stats.tool_calls,
                    stats.failures,
                    final_kind.map(|kind| kind.label()),
                    report::EXIT_NO_ANSWER,
                );
                return Err(AppError::Api(
                    "模型连续多次把输出预算耗在推理上，没有产出任何正文或工具调用；\
                     请降低思考档位或换用输出上限更大的模型"
                        .into(),
                ));
            }
            if level != ThinkingLevel::Off {
                level = ThinkingLevel::Off;
            }
            messages.push(json!({
                "role": "system",
                "content": empty_budget_instruction(deliverable),
            }));
            continue;
        }

        // 工具参数被截断：arguments 是半截 JSON，执行只会报错，必须让它重写
        if turn.truncated && !turn.tool_calls.is_empty() {
            truncate_retries += 1;
            if truncate_retries > MAX_TRUNCATE_RETRIES {
                traj.summary(
                    stats.steps,
                    stats.tool_calls,
                    stats.failures,
                    final_kind.map(|kind| kind.label()),
                    report::EXIT_NO_ANSWER,
                );
                return Err(AppError::Api(
                    "模型连续多次因长度上限被截断，无法生成完整内容；\
                     请缩短题目要求或换用更大输出上限的模型"
                        .into(),
                ));
            }
            messages.push(json!({
                "role": "system",
                "content": "你上一次的输出达到长度上限被服务端截断，工具收到的参数是不完整的 JSON，无法执行。\
                            请把正文压缩到 3000 字以内再调用一次：只保留结论、关键数字和必要的图表说明，\
                            不要重复原文，也不要在参数里写大段代码。"
            }));
            continue;
        }

        if turn.tool_calls.is_empty() {
            let text = sanitize(&turn.content);
            // 要求交附件却一个都没产出：先返工一次，仍不产出才认定失败
            if final_kind.is_some() && !artifact_ready {
                if rework_retries < MAX_REWORK && step + 1 < max_steps {
                    rework_retries += 1;
                    let kind = final_kind.map(|kind| kind.label()).unwrap_or("附件");
                    messages.push(echo(&turn, &text));
                    messages.push(json!({
                        "role": "system",
                        "content": format!(
                            "本题要求提交{kind}，但你还没有产出任何{kind}文件。{}\
                             现在立刻调用最终工具生成附件，不要再写一遍总结。",
                            missing_artifact_instruction(deliverable)
                        )
                    }));
                    traj.notice(step + 1, "rework");
                    continue;
                }
                let snippet: String = text.trim().chars().take(200).collect();
                traj.summary(
                    stats.steps,
                    stats.tool_calls,
                    stats.failures,
                    final_kind.map(|kind| kind.label()),
                    report::EXIT_VERIFY_FAIL,
                );
                let kind = final_kind.map(|kind| kind.label()).unwrap_or("附件");
                return Err(AppError::Api(format!(
                    "本题要求提交{kind}，但工具没有产出任何文件；\
                     已放弃提交（模型返回的是失败说明：{snippet}）"
                )));
            }

            if let Some(reason) = verify::structure(deliverable, &artifacts, task_dir) {
                traj.verify("structure", false, &reason);
                sink.on(AgentEvent::Verify {
                    ok: false,
                    detail: reason.clone(),
                });
                if rework_retries < MAX_REWORK && step + 1 < max_steps {
                    rework_retries += 1;
                    messages.push(echo(&turn, &text));
                    messages.push(json!({
                        "role": "system",
                        "content": format!(
                            "你刚才的交付没有通过自检：{reason}\n\
                             本题最终必须交付：{}。请补齐最终附件后再给结论；\
                             已经做过的分析不要重复。",
                            final_kind.map(|kind| kind.label()).unwrap_or("附件")
                        )
                    }));
                    // 丢掉旧的成品，只保留中间图（Word 里还要用）
                    artifacts.retain(|item| item.provisional);
                    artifact_ready = false;
                    finalize_sent = false;
                    traj.notice(step + 1, "rework");
                    continue;
                }
                traj.summary(
                    stats.steps,
                    stats.tool_calls,
                    stats.failures,
                    final_kind.map(|kind| kind.label()),
                    report::EXIT_VERIFY_FAIL,
                );
                return Err(AppError::Api(format!("自检未通过，已放弃提交：{reason}")));
            }
            traj.verify("structure", true, "");
            sink.on(AgentEvent::Verify {
                ok: true,
                detail: String::new(),
            });

            let text = if text.trim().is_empty() && artifact_ready {
                fallback_text(deliverable)
            } else {
                text
            };
            // 检查回合：只让模型对照题面复核一次，不给工具；失败按已有正文交
            let text = review(solver, &messages, &turn, &text, solver.review_level()).await;
            traj.summary(
                stats.steps,
                stats.tool_calls,
                stats.failures,
                final_kind.map(|kind| kind.label()),
                report::EXIT_OK,
            );
            crate::diag::log(
                "agent_next",
                &report::diagnosis(
                    deliverable.label(),
                    report::EXIT_OK,
                    stats.steps,
                    stats.tool_calls,
                    stats.failures,
                    started.elapsed().as_millis(),
                ),
            );
            return Ok(AgentAnswer {
                text,
                artifacts,
                deliverable,
            });
        }

        // 工具已关闭后模型仍返回 tool_calls：不再执行，直接收尾
        if tools_closed {
            traj.notice(step + 1, "tool_after_close");
            if artifact_ready {
                let text = fallback_text(deliverable);
                let text = review(solver, &messages, &turn, &text, solver.review_level()).await;
                traj.summary(
                    stats.steps,
                    stats.tool_calls,
                    stats.failures,
                    final_kind.map(|kind| kind.label()),
                    report::EXIT_OK,
                );
                return Ok(AgentAnswer {
                    text,
                    artifacts,
                    deliverable,
                });
            }
            traj.summary(
                stats.steps,
                stats.tool_calls,
                stats.failures,
                final_kind.map(|kind| kind.label()),
                report::EXIT_NO_ANSWER,
            );
            return Err(AppError::Api(format!(
                "工具连续失败 {MAX_TOOL_FAILURES} 次后模型仍未给出答案"
            )));
        }

        // 原样回填 assistant 消息：tool_calls 结构丢了下一轮就 400
        messages.push(turn.raw_message.clone());

        let mut advanced = false;
        for call in &turn.tool_calls {
            // 指纹归一化：改缩进、换行不能绕过「相同调用」去重
            let signature = format!(
                "{}\n{}",
                call.name,
                tooling::normalize_arguments(&call.arguments)
            );
            if !seen_calls.insert(signature) {
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call.id,
                    "content": json!({
                        "ok": false,
                        "error": "相同工具和参数已经执行过，请直接给出最终答案，不要重复调用"
                    })
                    .to_string(),
                }));
                traj.tool(
                    step + 1,
                    &call.name,
                    call.arguments.len(),
                    false,
                    false,
                    0,
                    &[],
                );
                traj.tool_error(
                    step + 1,
                    &call.name,
                    "相同工具和参数已经执行过（归一化后指纹一致）",
                );
                continue;
            }

            // 没发给它的工具一律不执行：防模型编工具名，也防历史里残留的旧定义
            if !offered.contains(&call.name) {
                let error = format!(
                    "工具 {} 本次请求没有提供（联网配额已用完，或该工具不存在）。请用已提供的工具或直接作答",
                    call.name
                );
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call.id,
                    "content": json!({"ok": false, "error": error}).to_string(),
                }));
                traj.tool(
                    step + 1,
                    &call.name,
                    call.arguments.len(),
                    false,
                    false,
                    0,
                    &[],
                );
                traj.tool_error(step + 1, &call.name, &error);
                crate::diag::log(
                    "agent_next",
                    &format!(
                        "第 {} 轮拒绝未提供的工具 {}：不在本题工具表内",
                        step + 1,
                        call.name
                    ),
                );
                continue;
            }

            stats.tool_calls += 1;
            let used = usage.get(&call.name).copied().unwrap_or(0);
            // 不按单个工具限次：只保留总熔断与联网配额
            let over_fuse = stats.tool_calls > tool_fuse;
            let over_web_budget =
                tooling::is_web_tool(&call.name) && used >= tooling::WEB_CALL_BUDGET;
            let guard_error = if over_fuse {
                fuse_blown = true;
                Some(format!(
                    "本题工具调用总次数已达上限（{tool_fuse} 次），请立刻收口：用已有结果作答或生成最终附件"
                ))
            } else if over_web_budget {
                Some(format!(
                    "本题联网检索已用完（上限 {} 次）。请立即用题面与已知信息作答，不要再调用任何网页工具。",
                    tooling::WEB_CALL_BUDGET
                ))
            } else {
                None
            };
            if let Some(error) = guard_error {
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call.id,
                    "content": json!({"ok": false, "error": error}).to_string(),
                }));
                traj.tool(
                    step + 1,
                    &call.name,
                    call.arguments.len(),
                    false,
                    false,
                    0,
                    &[],
                );
                traj.tool_error(step + 1, &call.name, &error);
                continue;
            }
            usage.insert(call.name.clone(), used + 1);

            // run_python 会先把脚本写成文件，这个文件不算「工具产出」，
            // 否则每次换文件名重跑都会被误判成有效调用。
            let excluded = if call.name == "run_python" {
                Some(run_python_file(&call.arguments))
            } else {
                None
            };
            let before = dir_signature(task_dir, excluded.as_deref());
            let tool_started = Instant::now();
            let outcome = match tokio::time::timeout(
                TOOL_TIMEOUT,
                tools.run(&call.name, &call.arguments, task_dir),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => Err(AppError::Api(format!(
                    "工具执行超过 {} 秒，已中止",
                    TOOL_TIMEOUT.as_secs()
                ))),
            };

            let receipt = match outcome {
                Ok(outcome) => {
                    tool_failures = 0;
                    last_tool_error = None;
                    // 工作区真的变了，才允许同一段 run_python 重跑
                    if matches!(call.name.as_str(), "write_file" | "install_packages") {
                        seen_calls.retain(|signature| !signature.starts_with("run_python\n"));
                    }
                    let ToolOutcome {
                        content: raw,
                        artifacts: produced,
                    } = outcome;
                    // 空转判定：工作区变了 / stdout 有新行 / 出现新产物路径，三选一即有效
                    let after = dir_signature(task_dir, excluded.as_deref());
                    let novel_output = context::novel_stdout(&raw, &mut seen_lines);
                    let new_artifact = produced
                        .iter()
                        .any(|artifact| !seen_paths.contains(&artifact.path));
                    let productive = before != after || novel_output || new_artifact;

                    let tail = context::stdout_tail(&raw, 3);
                    let detail = context::outcome_digest(&produced, tail.as_deref());
                    let tool_elapsed = tool_started.elapsed().as_millis();
                    let artifact_count = produced.len();
                    traj.tool(
                        step + 1,
                        &call.name,
                        call.arguments.len(),
                        true,
                        productive,
                        tool_elapsed,
                        &produced,
                    );
                    sink.on(AgentEvent::ToolCall {
                        step: step + 1,
                        name: call.name.clone(),
                        args: clip(&call.arguments, 240),
                        ok: true,
                        productive,
                        elapsed_ms: tool_elapsed as u64,
                        artifacts: artifact_count,
                        detail: detail.clone(),
                    });
                    for artifact in produced {
                        seen_paths.insert(artifact.path.clone());
                        if !artifact.provisional && final_kind == Some(artifact.kind) {
                            artifact_ready = true;
                        }
                        push_artifact(&mut artifacts, artifact);
                    }
                    // code_shot 会先清掉上一轮的同名/分页产物：被清掉的旧路径不能留着，
                    // 否则提交层会去上传一个已经不存在的文件（真机 project 用例已复现）
                    artifacts.retain(|item| item.path.is_file());
                    if artifact_ready && !deliverable_complete(deliverable, &artifacts) {
                        artifact_ready = false;
                    }
                    if productive {
                        idle = 0;
                        advanced = true;
                    } else {
                        idle += 1;
                        crate::diag::log(
                            "agent_next",
                            &format!(
                                "第 {} 轮工具 {} 成功但没有增量（连续空转 {} 次）",
                                step + 1,
                                call.name,
                                idle
                            ),
                        );
                    }
                    notes.record(&call.name, true, &detail);
                    tooling::enrich_receipt(&call.name, deliverable, raw)
                }
                Err(e) => {
                    tool_failures += 1;
                    stats.failures += 1;
                    last_tool_error = Some(format!("{}: {e}", call.name));
                    notes.record(&call.name, false, "");
                    let tool_elapsed = tool_started.elapsed().as_millis();
                    traj.tool(
                        step + 1,
                        &call.name,
                        call.arguments.len(),
                        false,
                        false,
                        tool_elapsed,
                        &[],
                    );
                    sink.on(AgentEvent::ToolCall {
                        step: step + 1,
                        name: call.name.clone(),
                        args: clip(&call.arguments, 240),
                        ok: false,
                        productive: false,
                        elapsed_ms: tool_elapsed as u64,
                        artifacts: 0,
                        detail: e.to_string(),
                    });
                    traj.tool_error(step + 1, &call.name, &e.to_string());
                    crate::diag::log(
                        "agent_next",
                        &format!(
                            "第 {} 轮工具 {} 失败（{}ms）: {e}",
                            step + 1,
                            call.name,
                            tool_started.elapsed().as_millis()
                        ),
                    );
                    json!({"ok": false, "error": e.to_string()}).to_string()
                }
            };

            messages.push(json!({
                "role": "tool",
                "tool_call_id": call.id,
                "content": receipt,
            }));
        }

        if advanced {
            stagnant = 0;
        } else {
            stagnant += 1;
            if stagnant >= 2 && final_kind.is_some() && !artifact_ready && !finalize_sent {
                messages.push(json!({
                    "role": "system",
                    "content": format!(
                        "连续两轮没有推进任何交付里程碑（没有新产物、没有新的成功回执）。\
                         立刻停止试探，按下面的步骤收口：{}",
                        missing_artifact_instruction(deliverable)
                    )
                }));
                traj.notice(step + 1, "stagnant");
                finalize_sent = true;
            }
        }

        // 最后一轮还只调工具没给答案：附件已产出就收尾，否则报错
        if step + 1 == max_steps {
            if artifact_ready && verify::structure(deliverable, &artifacts, task_dir).is_none() {
                traj.verify("structure", true, "");
            sink.on(AgentEvent::Verify {
                ok: true,
                detail: String::new(),
            });
                let text = fallback_text(deliverable);
                traj.summary(
                    stats.steps,
                    stats.tool_calls,
                    stats.failures,
                    final_kind.map(|kind| kind.label()),
                    report::EXIT_OK,
                );
                return Ok(AgentAnswer {
                    text,
                    artifacts,
                    deliverable,
                });
            }
            traj.summary(
                stats.steps,
                stats.tool_calls,
                stats.failures,
                final_kind.map(|kind| kind.label()),
                report::EXIT_NO_ANSWER,
            );
            return Err(AppError::Api(match last_tool_error {
                Some(error) => format!(
                    "智能体连续 {max_steps} 轮都在调用工具，未给出最终答案；\
                     最后一次工具失败：{error}"
                ),
                None => format!("智能体连续 {max_steps} 轮都在调用工具，未给出最终答案"),
            }));
        }
    }

    traj.summary(
        stats.steps,
        stats.tool_calls,
        stats.failures,
        final_kind.map(|kind| kind.label()),
        report::EXIT_NO_ANSWER,
    );
    Err(AppError::Api("智能体没有返回答案".into()))
}

#[derive(Default)]
struct Stats {
    steps: usize,
    tool_calls: usize,
    failures: usize,
}

/// 截断说明文本（工具参数/回执）：展示用，不参与判定
///
/// 按字符而不是字节截，避免把一个中文字切成半个。
fn clip(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max).collect();
    format!("{head}…")
}

/// 工具定义还该不该发给模型：只收窄联网这一项外部资源
fn definition_allowed(def: &Value, usage: &HashMap<String, usize>) -> bool {
    let Some(name) = def.pointer("/function/name").and_then(Value::as_str) else {
        return false;
    };
    if tooling::is_web_tool(name) {
        let used = usage.get(name).copied().unwrap_or(0);
        return used < tooling::WEB_CALL_BUDGET;
    }
    true
}

/// run_python 落盘的脚本文件名：它不算工具产出，不参与空转判定
fn run_python_file(arguments: &str) -> String {
    serde_json::from_str::<Value>(arguments)
        .ok()
        .and_then(|value| {
            value
                .get("file_name")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "main.py".to_string())
}

/// 工作区签名：文件名 + 大小 + 修改时间
///
/// 不读文件内容：一道题的产物可能有 13MB 的 docx，每次调用都哈希代价太高；
/// 改内容必然改修改时间，够用来判断「有没有变化」。
fn dir_signature(dir: &Path, exclude: Option<&str>) -> String {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return String::new();
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        // 轨迹是本模块自己写的；exclude 是 run_python 刚落盘的脚本
        if name == "trajectory.jsonl" || exclude == Some(name.as_str()) {
            continue;
        }
        let meta = entry.metadata().ok();
        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let stamp = meta
            .and_then(|m| m.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|span| span.as_nanos())
            .unwrap_or(0);
        items.push(format!("{name}:{size}:{stamp}"));
    }
    items.sort();
    items.join("|")
}

/// 检查回合：复核完整性，不调工具；失败按已有正文交
async fn review<S: Solver>(
    solver: &S,
    messages: &[Value],
    turn: &ChatTurn,
    text: &str,
    level: ThinkingLevel,
) -> String {
    const CHECK_PROMPT: &str = "复核上面的答案：是否答全了题目的每一问、数字是否来自真实运行结果、该交的附件是否已经产出。\
        不要输出任何检查过程、评价、结论或说明，不要出现「有问题」「原答案」「修正如下」「检查完毕」这类话。\
        需要改就直接输出改好后的最终答案正文；不需要改就原样输出最后那份答案正文。不要再调用工具。";
    let mut review = messages.to_vec();
    review.push(echo(turn, text));
    review.push(json!({"role": "system", "content": CHECK_PROMPT}));
    match tokio::time::timeout(
        model_timeout(level),
        solver.chat_messages_with(&review, None, level),
    )
    .await
    {
        Ok(Ok(reply)) => {
            let cleaned = sanitize(&reply.content);
            if cleaned.trim().is_empty() {
                text.to_string()
            } else {
                cleaned
            }
        }
        // 复核失败等于没复核：不能把一道已经做对的题变成失败
        _ => text.to_string(),
    }
}

fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

fn push_artifact(list: &mut Vec<Artifact>, artifact: Artifact) {
    if let Some(existing) = list.iter_mut().find(|item| item.path == artifact.path) {
        if existing.provisional && !artifact.provisional {
            existing.provisional = false;
        }
        return;
    }
    list.push(artifact);
}

fn deliverable_complete(deliverable: Deliverable, artifacts: &[Artifact]) -> bool {
    match deliverable {
        Deliverable::Project => artifacts
            .iter()
            .any(|item| item.kind == ArtifactKind::Source),
        _ => true,
    }
}

/// 附件已生成但模型没给出摘要时的兜底文案
fn fallback_text(deliverable: Deliverable) -> String {
    match deliverable {
        Deliverable::Text | Deliverable::Source => String::new(),
        Deliverable::Document => "以上是这次作业的完整分析和结论。".to_string(),
        Deliverable::Image => "以上是这次作业的运行结果。".to_string(),
        Deliverable::DocumentWithImage => "以上是这次作业的分析过程、图表和结论。".to_string(),
        Deliverable::CodeRun => "以上是这次作业的代码和运行结果。".to_string(),
        Deliverable::DocumentCode => "以上是这次作业的代码、运行结果和结论。".to_string(),
        Deliverable::Project => "以上是这次作业的设计实现、运行步骤和结论。".to_string(),
    }
}

/// 输出预算被思考占满时的补救指令
fn empty_budget_instruction(deliverable: Deliverable) -> &'static str {
    match deliverable {
        Deliverable::Project => {
            "你上一次的输出在发出工具调用之前就达到了长度上限（推理占满了预算）。\
             本轮立刻停止长篇推演：只调用一次 write_file 写一个文件，单文件不超过 150 行，\
             参数里只放源码，不要附带解释；写完后下一轮再写下一个文件。"
        }
        Deliverable::Document
        | Deliverable::DocumentWithImage
        | Deliverable::DocumentCode => {
            "你上一次的输出在给出正文前就达到了长度上限。\
             本轮不要写任何推演，直接调用 markdown_to_docx，正文控制在 3000 字以内。"
        }
        Deliverable::Image | Deliverable::CodeRun => {
            "你上一次的输出在调用工具前就达到了长度上限。\
             本轮不要写任何推演，直接调用工具生成图片。"
        }
        Deliverable::Text | Deliverable::Source => {
            "你上一次的输出在给出正文前就达到了长度上限。\
             本轮直接给出最终答案，不要写推演过程。"
        }
    }
}

/// 模型想收尾但最终附件还没产出时，告诉它差的那一步具体怎么做
fn missing_artifact_instruction(deliverable: Deliverable) -> &'static str {
    match deliverable {
        Deliverable::Document => {
            "把正文写成 Markdown（# 做章节标题），调用 markdown_to_docx 生成 Word。"
        }
        Deliverable::DocumentWithImage => {
            "把正文写成 Markdown，图表用 ![说明](图片的绝对路径) 引用，\
             然后调用 markdown_to_docx 生成 Word；图表本身不会自动进文档。"
        }
        Deliverable::DocumentCode => {
            "先调用 code_shot：一次会返回代码截图与终端运行结果截图两张，figures 里还有数据图表。\
             把正文写成 Markdown，用 ![说明](图片绝对路径) 把代码截图、终端截图和图表都按顺序插进正文，\
             再调用 markdown_to_docx 生成 Word。少一张都会被判为漏交。"
        }
        Deliverable::Project => {
            "先用 write_file 把每个源文件写完整（一个文件一次）；\
             再用 run_python 真跑入口脚本（file_name 与入口文件同名、code 传完整入口源码），\
             接着用 code_shot 生成代码截图与终端运行结果截图；\
             最后把两张截图用 ![说明](图片绝对路径) 写进正文，调用 markdown_to_docx 生成 Word 报告。"
        }
        Deliverable::Image | Deliverable::CodeRun => {
            "调用 code_shot（代码题）或 render_html_png（作图题）生成图片。"
        }
        Deliverable::Text | Deliverable::Source => "",
    }
}

/// 附件产出后的收尾指令：只谈内容，不谈交付物
fn artifact_done_notice(deliverable: Deliverable) -> &'static str {
    match deliverable {
        Deliverable::Document
        | Deliverable::DocumentWithImage
        | Deliverable::DocumentCode
        | Deliverable::Project => {
            "正文已经写完，不要再调用任何工具。用学生本人的口吻写 2-3 句结论：\
             关键数字和最终判断，就当作作业正文。不要提文件、文件名、图片数量、代码，\
             也不要写「报告已生成」「已整理」这类交付说明。"
        }
        Deliverable::Image | Deliverable::CodeRun => {
            "图片已经生成，不要再调用任何工具。用一句话说明这张图展示的是什么结果，\
             不要提工具、文件、截图数量。"
        }
        Deliverable::Text | Deliverable::Source => "不要再调用任何工具，直接给出答案正文。",
    }
}
