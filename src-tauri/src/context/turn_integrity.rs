use std::collections::{HashMap, HashSet};

use crate::context::entry::{Content, Entry, EntryId, Part};

#[derive(Clone, Debug, Default)]
pub struct IntegrityWithdrawals {
    pub withdrawn: HashSet<EntryId>,
    pub split_turn_count: usize,
    pub split_pair_count: usize,
}

fn parts(entry: &Entry) -> &[Part] {
    match &entry.content {
        Content::Text(_) => &[],
        Content::Parts(parts) => parts,
    }
}

fn call_ids(entry: &Entry) -> Vec<String> {
    parts(entry)
        .iter()
        .filter_map(|part| match part {
            Part::ToolCall { id, .. } if !id.is_empty() => Some(id.clone()),
            _ => None,
        })
        .collect()
}

fn result_call_ids(entry: &Entry) -> Vec<String> {
    parts(entry)
        .iter()
        .filter_map(|part| match part {
            Part::ToolResult { call_id, .. } if !call_id.is_empty() => Some(call_id.clone()),
            _ => None,
        })
        .collect()
}

/// 原子回合：带工具调用的助手条目 + 其声明的全部工具结果条目。
/// 推理链、正文、工具调用在同一助手 Entry 的不同 Part 中，天然不可拆。
pub fn compute_turn_groups(entries: &[Entry]) -> Vec<Vec<EntryId>> {
    let mut result_owner: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        for call_id in result_call_ids(entry) {
            result_owner.entry(call_id).or_default().push(index);
        }
    }
    let mut grouped: HashSet<usize> = HashSet::new();
    let mut groups = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if grouped.contains(&index) {
            continue;
        }
        let calls = call_ids(entry);
        if calls.is_empty() {
            continue;
        }
        let mut members = vec![index];
        for call_id in calls {
            if let Some(results) = result_owner.get(&call_id) {
                for result in results {
                    if !members.contains(result) {
                        members.push(*result);
                    }
                }
            }
        }
        if members.len() <= 1 {
            continue;
        }
        members.sort_unstable();
        for member in &members {
            grouped.insert(*member);
        }
        groups.push(
            members
                .into_iter()
                .map(|member| entries[member].id.clone())
                .collect(),
        );
    }
    groups
}

pub fn compute_integrity_withdrawals(
    entries: &[Entry],
    folded_ids: &HashSet<EntryId>,
    invisible_ids: Option<&HashSet<EntryId>>,
) -> IntegrityWithdrawals {
    let mut remaining = folded_ids.clone();
    let mut withdrawn = HashSet::new();
    let mut handled_turns: HashSet<usize> = HashSet::new();
    let mut handled_pairs: HashSet<String> = HashSet::new();
    let groups = compute_turn_groups(entries);

    let mut call_owner: HashMap<String, Vec<usize>> = HashMap::new();
    let mut result_entry_by_call: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        for call_id in call_ids(entry) {
            call_owner.entry(call_id).or_default().push(index);
        }
        for call_id in result_call_ids(entry) {
            result_entry_by_call.entry(call_id).or_default().push(index);
        }
    }

    let mut changed = true;
    while changed {
        changed = false;
        for (group_index, group) in groups.iter().enumerate() {
            if handled_turns.contains(&group_index) {
                continue;
            }
            let fold_count = group.iter().filter(|id| remaining.contains(*id)).count();
            if fold_count == 0 || fold_count == group.len() {
                continue;
            }
            let has_invisible = group
                .iter()
                .any(|id| invisible_ids.is_some_and(|set| set.contains(id)) && remaining.contains(id));
            let kept_count = group
                .iter()
                .filter(|id| !remaining.contains(*id) && !invisible_ids.is_some_and(|set| set.contains(*id)))
                .count();
            if has_invisible || kept_count == 0 {
                continue;
            }
            handled_turns.insert(group_index);
            for id in group {
                remaining.remove(id);
                withdrawn.insert(id.clone());
            }
            changed = true;
        }

        for (call_id, owners) in &call_owner {
            if handled_pairs.contains(call_id) {
                continue;
            }
            let Some(results) = result_entry_by_call.get(call_id) else {
                continue;
            };
            for owner in owners {
                for result in results {
                    let owner_id = &entries[*owner].id;
                    let result_id = &entries[*result].id;
                    if remaining.contains(owner_id) == remaining.contains(result_id) {
                        continue;
                    }
                    handled_pairs.insert(call_id.clone());
                    remaining.remove(owner_id);
                    remaining.remove(result_id);
                    withdrawn.insert(owner_id.clone());
                    withdrawn.insert(result_id.clone());
                    changed = true;
                }
            }
        }
    }

    IntegrityWithdrawals {
        withdrawn,
        split_turn_count: handled_turns.len(),
        split_pair_count: handled_pairs.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::entry::{Content, Origin, RenderRole};

    fn entry(id: &str, kind: EntryKind, parts: Vec<Part>) -> Entry {
        Entry {
            id: EntryId::new(id),
            kind,
            role: kind.role(),
            content: Content::Parts(parts),
            tags: Vec::new(),
            origin: Origin::Scene,
            created_seq: 1,
            tokens_est: 1,
        }
    }

    use crate::context::entry::EntryKind;

    #[test]
    fn withdraws_split_turn_atomically() {
        let entries = vec![
            entry(
                "assistant",
                EntryKind::Assistant,
                vec![
                    Part::Reasoning("think".into()),
                    Part::ToolCall {
                        id: "c1".into(),
                        name: "search".into(),
                        arguments: "{}".into(),
                    },
                ],
            ),
            entry(
                "result",
                EntryKind::ToolResult,
                vec![Part::ToolResult {
                    call_id: "c1".into(),
                    text: "ok".into(),
                }],
            ),
        ];
        let folded: HashSet<EntryId> = [EntryId::new("result")].into_iter().collect();
        let withdrawals = compute_integrity_withdrawals(&entries, &folded, None);
        assert!(withdrawals.withdrawn.contains(&EntryId::new("result")));
        assert!(withdrawals.withdrawn.contains(&EntryId::new("assistant")));
        assert_eq!(withdrawals.split_turn_count, 1);
    }

    #[test]
    fn complete_turn_and_pair_fold_without_withdrawal() {
        let entries = vec![
            entry(
                "assistant",
                EntryKind::Assistant,
                vec![
                    Part::Reasoning("think".into()),
                    Part::ToolCall {
                        id: "c1".into(),
                        name: "search".into(),
                        arguments: "{}".into(),
                    },
                ],
            ),
            entry(
                "result",
                EntryKind::ToolResult,
                vec![Part::ToolResult {
                    call_id: "c1".into(),
                    text: "ok".into(),
                }],
            ),
            entry("after", EntryKind::Assistant, vec![Part::Text("done".into())]),
        ];
        let folded: HashSet<EntryId> = [EntryId::new("assistant"), EntryId::new("result")]
            .into_iter()
            .collect();
        let withdrawals = compute_integrity_withdrawals(&entries, &folded, None);
        assert!(withdrawals.withdrawn.is_empty());
        assert_eq!(withdrawals.split_turn_count, 0);
        assert_eq!(withdrawals.split_pair_count, 0);
    }

    #[test]
    fn folding_only_call_withdraws_call_and_result() {
        let entries = vec![
            entry(
                "assistant",
                EntryKind::Assistant,
                vec![Part::ToolCall {
                    id: "c1".into(),
                    name: "search".into(),
                    arguments: "{}".into(),
                }],
            ),
            entry(
                "result",
                EntryKind::ToolResult,
                vec![Part::ToolResult {
                    call_id: "c1".into(),
                    text: "ok".into(),
                }],
            ),
        ];
        let folded: HashSet<EntryId> = [EntryId::new("assistant")].into_iter().collect();
        let withdrawals = compute_integrity_withdrawals(&entries, &folded, None);
        assert!(withdrawals.withdrawn.contains(&EntryId::new("assistant")));
        assert!(withdrawals.withdrawn.contains(&EntryId::new("result")));
    }

    #[test]
    fn parallel_calls_form_atomic_turn_group() {
        let entries = vec![
            entry(
                "assistant",
                EntryKind::Assistant,
                vec![
                    Part::ToolCall {
                        id: "c1".into(),
                        name: "a".into(),
                        arguments: "{}".into(),
                    },
                    Part::ToolCall {
                        id: "c2".into(),
                        name: "b".into(),
                        arguments: "{}".into(),
                    },
                ],
            ),
            entry(
                "r1",
                EntryKind::ToolResult,
                vec![Part::ToolResult {
                    call_id: "c1".into(),
                    text: "one".into(),
                }],
            ),
            entry(
                "r2",
                EntryKind::ToolResult,
                vec![Part::ToolResult {
                    call_id: "c2".into(),
                    text: "two".into(),
                }],
            ),
        ];
        let groups = compute_turn_groups(&entries);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 3);
        let folded: HashSet<EntryId> = [EntryId::new("r1"), EntryId::new("r2")]
            .into_iter()
            .collect();
        let withdrawals = compute_integrity_withdrawals(&entries, &folded, None);
        assert_eq!(withdrawals.withdrawn.len(), 3);
    }
}
