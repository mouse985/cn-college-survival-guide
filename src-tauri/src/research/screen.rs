//! 文献筛选（screen_literature）—— 基于纳入/排除标准的可审计筛选
//!
//! 相关性判断由 LLM 做，本模块只做三件确定性的事：
//!   1. 给标准模板与提示词，约束逐条判定；
//!   2. 校验判定完整性：不引用候选之外的文献、理由非空、不重复；
//!   3. 统计并落盘留痕，每条判定带 confirmed=false 等待人工确认。
//!
//! 真实性约束：不合格的判定不落盘（issues 非空时直接返回问题清单）。

use crate::error::{AppError, Result};
use crate::research::paper::Paper;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const DECISIONS: [&str; 3] = ["include", "exclude", "maybe"];

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Criteria {
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Decision {
    pub ref_key: String,
    pub decision: String,
    pub reason: String,
}

/// 模型判定入参（宽松 JSON：ref 或 doi 任一）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RawDecision {
    #[serde(default)]
    pub ref_key: String,
    #[serde(default, alias = "ref")]
    pub ref_alias: String,
    #[serde(default, alias = "doi")]
    pub doi: String,
    pub decision: String,
    #[serde(default)]
    pub reason: String,
}

impl RawDecision {
    /// ref / ref 别名 / doi 三者取第一个非空者
    pub fn key(&self) -> String {
        for k in [&self.ref_key, &self.ref_alias, &self.doi] {
            let k = k.trim();
            if !k.is_empty() {
                return k.to_string();
            }
        }
        String::new()
    }
}

/// 未传 decisions 时返回提示词，由模型逐条判定后再传回校验
pub fn build_prompt(question: &str, criteria: &Criteria, candidates: &[Paper]) -> String {
    let mut lines = vec![
        "请按纳入/排除标准逐条筛选下列候选文献。".to_string(),
        format!("研究问题：{}", if question.trim().is_empty() { "（未提供）" } else { question }),
        String::new(),
        "纳入标准：".to_string(),
    ];
    if criteria.include.is_empty() {
        lines.push("- （待补充）".into());
    } else {
        lines.extend(criteria.include.iter().map(|s| format!("- {s}")));
    }
    lines.push(String::new());
    lines.push("排除标准：".to_string());
    if criteria.exclude.is_empty() {
        lines.push("- （待补充）".into());
    } else {
        lines.extend(criteria.exclude.iter().map(|s| format!("- {s}")));
    }
    lines.push(String::new());
    lines.push("候选文献：".to_string());
    for (i, c) in candidates.iter().enumerate() {
        let key = c.pub_ref.trim();
        let key = if key.is_empty() { c.normalized_doi() } else { key.to_string() };
        lines.push(format!("{}. [{}] {} {}", i + 1, key, c.year, c.title));
        let ab: String = c.abstract_text.chars().take(200).collect();
        if !ab.is_empty() {
            lines.push(format!("   摘要：{ab}"));
        }
    }
    lines.extend([
        String::new(),
        "输出严格 JSON 数组，每项含 ref、decision(include|exclude|maybe)、reason。".to_string(),
        "reason 必须基于标题或摘要的具体内容，不得空泛。".to_string(),
        r#"示例：[{"ref": "W123", "decision": "include", "reason": "该文直接研究……"}]"#.to_string(),
    ]);
    lines.join("\n")
}

/// 校验结果
pub struct Validation {
    pub issues: Vec<String>,
    pub pending: Vec<String>,
    pub counts: Counts,
}

#[derive(Serialize, Default, Clone, Debug)]
pub struct Counts {
    pub candidates: usize,
    pub include: usize,
    pub exclude: usize,
    pub maybe: usize,
    pub pending: usize,
}

pub fn validate(
    criteria: &Criteria,
    candidates: &[Paper],
    decisions: &[RawDecision],
) -> Validation {
    let mut issues = Vec::new();
    if !criteria.include.iter().any(|s| !s.trim().is_empty()) {
        issues.push("缺少纳入标准（criteria.include）".into());
    }
    if !criteria.exclude.iter().any(|s| !s.trim().is_empty()) {
        issues.push("缺少排除标准（criteria.exclude）".into());
    }

    let mut cand: std::collections::HashMap<String, ()> = std::collections::HashMap::new();
    for c in candidates {
        let doi = c.normalized_doi();
        for k in [c.pub_ref.trim(), doi.as_str()] {
            if !k.is_empty() {
                cand.insert(k.to_string(), ());
            }
        }
    }
    if cand.is_empty() {
        issues.push("候选中没有可用的 ref/doi，无法关联判定".into());
    }

    let mut seen = std::collections::HashSet::new();
    let mut counts = Counts { candidates: cand.len(), ..Default::default() };
    for (i, d) in decisions.iter().enumerate() {
        let r = d.key();
        if r.is_empty() {
            issues.push(format!("第 {} 条判定缺少 ref/doi", i + 1));
            continue;
        }
        if !cand.contains_key(&r) {
            issues.push(format!("判定引用了候选之外的文献：{r}"));
            continue;
        }
        if !DECISIONS.contains(&d.decision.as_str()) {
            issues.push(format!("{r} 的 decision 必须是 include/exclude/maybe"));
        }
        if d.reason.trim().is_empty() {
            issues.push(format!("{r} 缺少筛选理由"));
        }
        if !seen.insert(r.clone()) {
            issues.push(format!("{r} 重复判定"));
        }
        match d.decision.as_str() {
            "include" => counts.include += 1,
            "exclude" => counts.exclude += 1,
            "maybe" => counts.maybe += 1,
            _ => {}
        }
    }

    let pending: Vec<String> = cand
        .keys()
        .filter(|k| !seen.contains(*k))
        .cloned()
        .collect();
    counts.pending = pending.len();
    Validation { issues, pending, counts }
}

/// 筛选记录（落盘留痕）
#[derive(Serialize)]
struct ScreenRecord<'a> {
    question: &'a str,
    criteria: &'a Criteria,
    counts: &'a Counts,
    decisions: serde_json::Value,
    created_at: String,
}

/// 合格判定落盘 `screenings/screen-<ts>.json`；confirmed=false 待人工确认
pub fn save_record(
    dir: &Path,
    question: &str,
    criteria: &Criteria,
    decisions: &[RawDecision],
    counts: &Counts,
) -> Result<String> {
    let out = dir.join("screenings");
    std::fs::create_dir_all(&out)
        .map_err(|e| AppError::Io(format!("创建 {} 失败: {e}", out.display())))?;
    let ts = chrono_now();
    let arr: Vec<serde_json::Value> = decisions
        .iter()
        .map(|d| {
            serde_json::json!({
                "ref": d.key(),
                "decision": d.decision,
                "reason": d.reason,
                "confirmed": false,
            })
        })
        .collect();
    let rec = ScreenRecord { question, criteria, counts, decisions: serde_json::Value::Array(arr), created_at: ts.clone() };
    let path = out.join(format!("screen-{ts}.json"));
    let text = serde_json::to_string_pretty(&rec)
        .map_err(|e| AppError::Store(format!("序列化筛选记录失败: {e}")))?;
    std::fs::write(&path, text)
        .map_err(|e| AppError::Io(format!("写入 {} 失败: {e}", path.display())))?;
    Ok(path.display().to_string())
}

/// 本地时间戳（不引入 chrono，用 unix 秒足够唯一）
fn chrono_now() -> String {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("ts{ts}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(key_ref: &str, doi: &str) -> Paper {
        Paper { pub_ref: key_ref.into(), doi: doi.into(), title: "t".into(), ..Default::default() }
    }

    #[test]
    fn rejects_out_of_pool_and_empty_reason() {
        let candidates = vec![cand("W1", ""), cand("", "10.1/a")];
        let criteria = Criteria { include: vec!["相关".into()], exclude: vec!["非学术".into()] };
        let decisions = vec![
            RawDecision { ref_key: "W9".into(), ref_alias: String::new(), doi: String::new(), decision: "include".into(), reason: "r".into() },
            RawDecision { ref_key: String::new(), ref_alias: String::new(), doi: "10.1/a".into(), decision: "exclude".into(), reason: String::new() },
        ];
        let v = validate(&criteria, &candidates, &decisions);
        assert!(v.issues.iter().any(|s| s.contains("候选之外的文献")));
        assert!(v.issues.iter().any(|s| s.contains("缺少筛选理由")));
        assert_eq!(v.counts.include, 0, "引用池外文献的判定不计入统计");
        assert_eq!(v.counts.pending, 2);
    }

    #[test]
    fn prompt_lists_candidates_with_refs() {
        let candidates = vec![cand("W1", "")];
        let p = build_prompt("q", &Criteria::default(), &candidates);
        assert!(p.contains("[W1]"));
        assert!(p.contains("include|exclude|maybe"));
    }
}
