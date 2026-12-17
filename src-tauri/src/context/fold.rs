use serde::{Deserialize, Serialize};

use crate::context::entry::{Entry, EntryId};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(transparent)]
pub struct FoldId(pub String);

impl FoldId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for FoldId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum FoldSource {
    Entry(EntryId),
    Group(FoldId),
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SummaryProducer {
    Machine,
    Model,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FoldGroup {
    pub id: FoldId,
    pub sources: Vec<FoldSource>,
    pub effective_entries: Vec<EntryId>,
    pub summary: Entry,
    pub producer: SummaryProducer,
    pub anchor_seq: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FoldView {
    pub top_level: Vec<FoldGroup>,
    pub covered: std::collections::HashSet<EntryId>,
}

pub fn fold_view(fold_groups: &[FoldGroup], restored: &std::collections::HashSet<FoldId>) -> FoldView {
    let active: Vec<&FoldGroup> = fold_groups
        .iter()
        .filter(|group| !restored.contains(&group.id))
        .collect();
    let mut superseded: std::collections::HashSet<FoldId> = std::collections::HashSet::new();
    for group in &active {
        for source in &group.sources {
            if let FoldSource::Group(child) = source {
                if child != &group.id {
                    superseded.insert(child.clone());
                }
            }
        }
    }
    let mut top_level = Vec::new();
    let mut covered = std::collections::HashSet::new();
    for group in active {
        if superseded.contains(&group.id) {
            continue;
        }
        for entry_id in &group.effective_entries {
            covered.insert(entry_id.clone());
        }
        top_level.push(group.clone());
    }
    FoldView { top_level, covered }
}

pub fn collect_effective(
    sources: &[FoldSource],
    entries: &[Entry],
    fold_groups: &[FoldGroup],
    restored: &std::collections::HashSet<FoldId>,
) -> std::result::Result<Vec<EntryId>, String> {
    let mut result: Vec<EntryId> = Vec::new();
    let push_unique = |id: EntryId, result: &mut Vec<EntryId>| {
        if !result.contains(&id) {
            result.push(id);
        }
    };
    for source in sources {
        match source {
            FoldSource::Entry(entry_id) => {
                if !entries.iter().any(|entry| &entry.id == entry_id) {
                    return Err(format!("unknown entry: {entry_id}"));
                }
                push_unique(entry_id.clone(), &mut result);
            }
            FoldSource::Group(fold_id) => {
                let group = fold_groups
                    .iter()
                    .find(|group| &group.id == fold_id)
                    .ok_or_else(|| format!("unknown fold group: {fold_id}"))?;
                if restored.contains(fold_id) {
                    return Err(format!("fold group already restored: {fold_id}"));
                }
                for entry_id in &group.effective_entries {
                    push_unique(entry_id.clone(), &mut result);
                }
            }
        }
    }
    Ok(result)
}

pub fn anchor_seq_for(effective: &[EntryId], entries: &[Entry]) -> Option<u64> {
    effective
        .iter()
        .filter_map(|id| entries.iter().find(|entry| &entry.id == id))
        .map(|entry| entry.created_seq)
        .min()
}
