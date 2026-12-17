//! 任务清单：按 codex 的 update_plan 形状，状态落 plan.json。

use crate::error::AppError;
use crate::toolkit::host::ToolHost;
use crate::toolkit::outcome::Outcome;
use crate::toolkit::registry::Needs;
use crate::toolkit::registry::ToolDesc;

pub const NAME: &str = "update_plan";

const MIN_STEPS: usize = 3;
const MAX_STEPS: usize = 10;

pub const DESC: ToolDesc = ToolDesc {
    name: NAME,
    group: "plan",
    definition,
    run: Some(run),
    run_async: None,
    needs: Needs::FILE,
};

pub fn definition() -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": NAME,
            "description": "维护本次任务的步骤清单：开始前建 3~10 步，每完成一步就更新状态。每次调用都提交完整清单（全量替换），同一时间只允许一步在进行中。",
            "parameters": {
                "type": "object",
                "properties": {
                    "explanation": {
                        "type": "string",
                        "description": "可选，一句话说明为什么调整计划"
                    },
                    "plan": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "step": { "type": "string" },
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "completed"]
                                }
                            },
                            "required": ["step", "status"]
                        }
                    }
                },
                "required": ["plan"]
            }
        }
    })
}

pub fn run(host: &ToolHost, args: &serde_json::Value) -> crate::error::Result<Outcome> {
    let dir = host.work_dir()?.clone();
    let steps = args
        .get("plan")
        .and_then(|v| v.as_array())
        .ok_or_else(|| AppError::Api("update_plan 需要 plan 数组".into()))?;
    if steps.len() < MIN_STEPS || steps.len() > MAX_STEPS {
        return Err(AppError::Api(format!(
            "计划需要 {MIN_STEPS}~{MAX_STEPS} 步，当前 {} 步",
            steps.len()
        )));
    }
    let mut items = Vec::with_capacity(steps.len());
    let mut running = 0usize;
    let mut done = 0usize;
    let mut current = String::new();
    for item in steps {
        let step = item
            .get("step")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_string();
        if step.is_empty() {
            return Err(AppError::Api("计划里有空步骤".into()));
        }
        let status = item
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if !matches!(status, "pending" | "in_progress" | "completed") {
            return Err(AppError::Api(format!("非法状态：{status}")));
        }
        if status == "in_progress" {
            running += 1;
            current = step.clone();
        }
        if status == "completed" {
            done += 1;
        }
        items.push(serde_json::json!({ "step": step, "status": status }));
    }
    if running > 1 {
        return Err(AppError::Api("同一时间只允许一步 in_progress".into()));
    }
    let body = serde_json::json!({
        "explanation": args.get("explanation").and_then(|v| v.as_str()).unwrap_or_default(),
        "plan": items,
    });
    std::fs::write(
        dir.join("plan.json"),
        serde_json::to_vec_pretty(&body).unwrap_or_default(),
    )
    .map_err(|e| AppError::Io(format!("写入 plan.json 失败：{e}")))?;
    let total = items.len();
    let tail = if running == 1 {
        format!("，当前 {current}")
    } else {
        String::new()
    };
    Ok(Outcome::text(format!("计划已更新 {done}/{total}{tail}")))
}
