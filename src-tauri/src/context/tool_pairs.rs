use std::collections::{HashMap, HashSet};

use crate::context::entry::{Content, Entry, Part};

fn parts(entry: &Entry) -> &[Part] {
    match &entry.content {
        Content::Text(_) => &[],
        Content::Parts(parts) => parts,
    }
}

pub fn build_tool_pair_extremes(entries: &[Entry]) -> HashMap<String, (usize, usize)> {
    let mut extremes: HashMap<String, (usize, usize)> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        for part in parts(entry) {
            let call_id = match part {
                Part::ToolCall { id, .. } => id.as_str(),
                Part::ToolResult { call_id, .. } => call_id.as_str(),
                _ => continue,
            };
            if call_id.is_empty() {
                continue;
            }
            match extremes.get_mut(call_id) {
                Some(range) => {
                    if index < range.0 {
                        range.0 = index;
                    }
                    if index > range.1 {
                        range.1 = index;
                    }
                }
                None => {
                    extremes.insert(call_id.to_string(), (index, index));
                }
            }
        }
    }
    extremes
}

fn compress_call_ids(entries: &[Entry]) -> HashSet<String> {
    let mut ids = HashSet::new();
    for entry in entries {
        for part in parts(entry) {
            if let Part::ToolCall { id, name, .. } = part {
                if name == "compress" {
                    ids.insert(id.clone());
                }
            }
        }
    }
    ids
}

pub fn adjust_boundaries_for_tool_pairs(
    start_index: usize,
    end_index: usize,
    entries: &[Entry],
    extremes: Option<&HashMap<String, (usize, usize)>>,
) -> (usize, usize) {
    let built = build_tool_pair_extremes(entries);
    let pair_extremes = extremes.unwrap_or(&built);
    let compressed = compress_call_ids(entries);
    let mut new_start = start_index;
    let mut new_end = end_index.min(entries.len().saturating_sub(1));
    let mut settled: HashSet<String> = HashSet::new();
    let mut changed = true;
    while changed {
        changed = false;
        let mut index = new_start;
        while index <= new_end && index < entries.len() {
            for part in parts(&entries[index]) {
                let call_id = match part {
                    Part::ToolCall { id, .. } => id.as_str(),
                    Part::ToolResult { call_id, .. } => call_id.as_str(),
                    _ => continue,
                };
                if call_id.is_empty() || compressed.contains(call_id) || settled.contains(call_id) {
                    continue;
                }
                settled.insert(call_id.to_string());
                if let Some(&(low, high)) = pair_extremes.get(call_id) {
                    if low < new_start {
                        new_start = low;
                        changed = true;
                    }
                    if high > new_end {
                        new_end = high;
                        changed = true;
                    }
                }
            }
            index += 1;
        }
    }
    (new_start, new_end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::entry::{EntryDraft, EntryId, EntryKind, Origin, RenderRole};

    fn entry(id: &str, parts: Vec<Part>) -> Entry {
        Entry {
            id: EntryId::new(id),
            kind: EntryKind::Assistant,
            role: RenderRole::Assistant,
            content: Content::Parts(parts),
            tags: Vec::new(),
            origin: Origin::Scene,
            created_seq: 1,
            tokens_est: 1,
        }
    }

    #[test]
    fn widens_to_fixed_point_for_interleaved_pairs() {
        let entries = vec![
            entry(
                "a",
                vec![Part::ToolCall {
                    id: "c1".into(),
                    name: "search".into(),
                    arguments: "{}".into(),
                }],
            ),
            entry(
                "b",
                vec![Part::ToolCall {
                    id: "c2".into(),
                    name: "read".into(),
                    arguments: "{}".into(),
                }],
            ),
            entry(
                "c",
                vec![Part::ToolResult {
                    call_id: "c1".into(),
                    text: "r1".into(),
                }],
            ),
            entry(
                "d",
                vec![Part::ToolResult {
                    call_id: "c2".into(),
                    text: "r2".into(),
                }],
            ),
        ];
        let (start, end) = adjust_boundaries_for_tool_pairs(1, 2, &entries, None);
        assert_eq!((start, end), (0, 3));
    }

    #[test]
    fn duplicate_call_id_spans_all_occurrences() {
        let entries = vec![
            entry(
                "a",
                vec![Part::ToolCall {
                    id: "dup".into(),
                    name: "search".into(),
                    arguments: "{}".into(),
                }],
            ),
            entry(
                "b",
                vec![Part::ToolCall {
                    id: "dup".into(),
                    name: "search".into(),
                    arguments: "{}".into(),
                }],
            ),
            entry(
                "c",
                vec![Part::ToolResult {
                    call_id: "dup".into(),
                    text: "r".into(),
                }],
            ),
        ];
        let (start, end) = adjust_boundaries_for_tool_pairs(1, 1, &entries, None);
        assert_eq!((start, end), (0, 2));
    }

    #[test]
    fn compress_call_pair_is_not_widened() {
        let entries = vec![
            entry(
                "call",
                vec![Part::ToolCall {
                    id: "cc".into(),
                    name: "compress".into(),
                    arguments: "{}".into(),
                }],
            ),
            entry(
                "mid",
                vec![Part::Text("mid".into())],
            ),
            entry(
                "res",
                vec![Part::ToolResult {
                    call_id: "cc".into(),
                    text: "ok".into(),
                }],
            ),
        ];
        let (start, end) = adjust_boundaries_for_tool_pairs(0, 0, &entries, None);
        assert_eq!((start, end), (0, 0));
    }

    #[test]
    fn chain_expansion_reaches_fixed_point() {
        let entries = vec![
            entry(
                "a",
                vec![Part::ToolCall {
                    id: "c1".into(),
                    name: "x".into(),
                    arguments: "{}".into(),
                }],
            ),
            entry(
                "b",
                vec![
                    Part::ToolResult {
                        call_id: "c1".into(),
                        text: "r1".into(),
                    },
                    Part::ToolCall {
                        id: "c2".into(),
                        name: "y".into(),
                        arguments: "{}".into(),
                    },
                ],
            ),
            entry(
                "c",
                vec![Part::ToolResult {
                    call_id: "c2".into(),
                    text: "r2".into(),
                }],
            ),
        ];
        let (start, end) = adjust_boundaries_for_tool_pairs(1, 1, &entries, None);
        assert_eq!((start, end), (0, 2));
    }
}
