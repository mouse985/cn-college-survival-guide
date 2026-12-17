use std::collections::{HashMap, HashSet};

use crate::context::entry::{Entry, EntryId, Tag};
use crate::context::fold::{FoldId, FoldView};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionHit {
    pub entry_id: EntryId,
    pub fold_id: Option<FoldId>,
    pub score: usize,
    pub snippet: String,
    pub tags: Vec<Tag>,
    pub created_seq: u64,
}

pub fn search_folded(
    entries: &[Entry],
    view: &FoldView,
    expired: &HashSet<EntryId>,
    truncations: &HashMap<EntryId, usize>,
    query: &str,
) -> Vec<SessionHit> {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|term| term.to_lowercase())
        .filter(|term| !term.is_empty())
        .collect();
    if terms.is_empty() {
        return Vec::new();
    }

    let mut fold_of: HashMap<&EntryId, &FoldId> = HashMap::new();
    for group in &view.top_level {
        for entry_id in &group.effective_entries {
            fold_of.insert(entry_id, &group.id);
        }
    }

    let mut hits = Vec::new();
    for entry in entries {
        if !view.covered.contains(&entry.id) || expired.contains(&entry.id) {
            continue;
        }
        let content = match truncations.get(&entry.id) {
            Some(limit) => entry.content.truncated_to(*limit),
            None => entry.content.clone(),
        };
        let text = content.plain_text();
        let (score, first_pos) = score_terms(&text, &terms);
        if score == 0 {
            continue;
        }
        hits.push(SessionHit {
            entry_id: entry.id.clone(),
            fold_id: fold_of.get(&entry.id).map(|id| (*id).clone()),
            score,
            snippet: snippet(&text, first_pos, 120),
            tags: entry.tags.clone(),
            created_seq: entry.created_seq,
        });
    }
    hits.sort_by(|left, right| {
        right
            .score
            .cmp(&left.score)
            .then(left.created_seq.cmp(&right.created_seq))
    });
    hits
}

fn score_terms(text: &str, terms: &[String]) -> (usize, usize) {
    let lowered = text.to_lowercase();
    let mut score = 0usize;
    let mut first_pos = usize::MAX;
    for (char_pos, (byte_pos, _)) in lowered.char_indices().enumerate() {
        for term in terms {
            if lowered[byte_pos..].starts_with(term.as_str()) {
                score += 1;
                if char_pos < first_pos {
                    first_pos = char_pos;
                }
            }
        }
    }
    if first_pos == usize::MAX {
        (0, 0)
    } else {
        (score, first_pos)
    }
}

fn snippet(text: &str, first_char_pos: usize, limit: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return text.to_string();
    }
    let half = limit / 2;
    let start = first_char_pos.saturating_sub(half);
    let end = (start + limit).min(chars.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('…');
    }
    out
}
