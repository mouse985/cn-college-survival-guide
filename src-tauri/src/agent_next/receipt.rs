use serde_json::Value;

pub fn outcome_digest(artifacts: &[crate::agent::Artifact], stdout_tail: Option<&str>) -> String {
    let names: Vec<String> = artifacts
        .iter()
        .filter_map(|item| item.path.file_name())
        .map(|name| name.to_string_lossy().to_string())
        .collect();
    if !names.is_empty() {
        return names.join("、");
    }
    stdout_tail.map(digest).unwrap_or_default()
}

pub fn stdout_tail(receipt: &str, lines: usize) -> Option<String> {
    let value: Value = serde_json::from_str(receipt).ok()?;
    let stdout = value.get("stdout").and_then(Value::as_str)?;
    let all: Vec<&str> = stdout.lines().filter(|line| !line.trim().is_empty()).collect();
    let start = all.len().saturating_sub(lines);
    let tail = all[start..].join(" ");
    if tail.trim().is_empty() {
        None
    } else {
        Some(tail)
    }
}

pub fn novel_stdout(receipt: &str, seen: &mut std::collections::HashSet<String>) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(receipt) else {
        return false;
    };
    let Some(stdout) = value.get("stdout").and_then(Value::as_str) else {
        return false;
    };
    let mut novel = false;
    for line in stdout.lines() {
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        if seen.insert(text.to_string()) {
            novel = true;
        }
    }
    novel
}

fn digest(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|ch| if ch.is_whitespace() { ' ' } else { ch })
        .collect();
    flat.split_whitespace().collect::<Vec<_>>().join(" ")
}
