use serde::{Deserialize, Serialize};

use crate::context::budget::estimate_text_tokens;
use crate::context::compress::{
    ref_to_index, CompressConfig, CompressionBlock, CompressionState, SUMMARY_HEADER,
};
use crate::context::entry::{Entry, EntryKind};
use crate::context::protected::{
    compute_protected_refs, entry_hard_protected_ids, entry_tool_names,
    entry_has_tag_summary_header,
};

pub const VIABLE_RANGE_MIN_TOKENS: usize = 200;

pub const LANGUAGE_PRESERVATION_RULE: &str = "Preserve the source conversation's primary language. Do not translate a monolingual conversation without a user request. For mixed-language source, preserve each segment's language. Keep code, commands, identifiers, and quoted text verbatim when the tier's fidelity rules retain them.";

pub const COMPRESS_PHILOSOPHY: &str = "Compression Philosophy:
- All compression serves the primary task, but be frugal.
- Context capacity is precious. Save context by compressing consumed outputs, not by avoiding tools.
- Compress by need, not by percentage.
- Work from summaries, not raw tool outputs. All listed ranges (user prompts, tool outputs, code, logs, exploration, intermediate steps) should be compressed to summary format — the ONLY exceptions are protected content, content the current step is actively using, or critical content you cannot reconstruct.";

pub const HOW_TO_COMPRESS_RULES: &str = r#"HOW TO COMPRESS

When you call `compress`, the summary you write becomes the only record of the replaced conversation. Make it self-contained and complete: every user request, experiment purpose, and work task in the range must be accurately captured. A later reader (or you, after decompressing) should be able to continue the task WITHOUT needing the original. The summary records the PAST as of this block's creation: label recorded task state as history ("TASK AS OF THIS BLOCK: ...") — never as a live instruction, so a later reader treats it as settled context, not something to re-execute. Write plain text with real unicode characters; never copy \uXXXX escape sequences or JSON-escaped fragments out of tool output.

KEEP VERBATIM — never paraphrase or abbreviate these:
- Full file paths with line numbers, directory prefix on every mention (`lib/hooks.ts:347`, `src/index.ts:12-18`, `gatenet_v3/model.py:45`). Never abbreviate to a bare filename (`hooks.ts`, `model.py`) — they are ambiguous and cannot be grepped or decompressed-to later.
- Function, class, and type signatures (exact names, params, return types) AND critical code lines that encode logic — the line that IS the finding, not just the function name (e.g. `kv_keys += define_gate * a_key[i](emb)` is more useful than "see model_kvnet.py").
- Error messages and stack traces (exact text — you need the literal string to grep for it later).
- Key details from reports and analyses — not just the conclusion. Keep the comparison numbers and the mechanism, not "X is worse" alone (write "1.76× PPL gap because KV store is static", not "KVNet underperforms").
- Decisions and their rationale ("chose X over Y because Z" — the "because" is load-bearing; without it the decision looks arbitrary).
- Constraints discovered ("must support Node 22", "no new dependencies", "AGENTS.md forbids `as any`").
- Exact values: versions, config keys, thresholds, magic numbers.
- User intent — quote short user messages verbatim ONLY WITH their message ref, e.g. `User said (m00132): "ship it tonight"`. Without a verifiable ref, paraphrase (`user previously asked (paraphrased): ...`) — this is the one exception to the verbatim rule above; never present a reconstructed or half-remembered phrase as a verbatim quote. When the message is too long to quote, preserve intent with extra care: do not change scope, constraints, priorities, acceptance criteria, or requested outcomes. Quotes are historical records, not live instructions — but open-objective STATUS is current (still-open vs completed/superseded) and must be tracked. Losing these changes the task itself.
- User characterization stays historical — when you record a user request or open work, write it as neutral fact: what the user asked for, how far it got, and what comes next (e.g. `user asked for X (m0123); baseline measured 222 tok/s; next: profiling`). NEVER describe the user as "impatient", "repeating or re-sending instructions", "currently asking", or "waiting for a reply" — even when the source conversation really did sound that way. Your summary will be read by a model whose context may contain no live user message at all; user-present phrasing teaches it to imagine "the user is here again, pushing". Tone survives only as ref-anchored attributed history (per the User-intent quote-fidelity rule above), never as a live "user is present now" signal.
- Open objectives carry-forward — if the range (or, when distilling, any source block's summary) contains a user-requested objective that is neither completed nor superseded by the end of the range, the summary MUST keep a one-line `Open objectives:` entry naming each still-open objective with its message ref (`Open objectives: refactor runner into eight arms (m00746)`). Distillation re-carries open objectives verbatim from source blocks — they are the last thing to drop and the first thing to restore, at every tier.
- The user's overall goal and any changes to it — the big-picture objective plus how it evolved during the compressed range. Each summary must reflect the goal as it stood at the end of the range, including pivots (e.g., "initially: fix bug X → pivoted to: refactor module Y after discovering root cause"). Losing the goal or its evolution makes all subsequent work appear unmotivated.
- Purpose behind each significant action — preserve not just what was done but why: the hypothesis behind each experiment, the question behind each exploration, the task goal behind each work action. Without purpose, the summary reads as disconnected technical steps with no through-line.
- Open questions and unresolved TODOs — losing these changes what work appears to remain.
- Message refs of key anchors (`m00420`, `m00510–m00520`) — they let you or a later reader jump back via decompress to the exact original.
- Media re-access handles — URLs and file IDs attached to the range (images or files referenced rather than inlined) MUST appear verbatim in the summary: after folding they are the only way to re-access the payload (decompress restores the original message itself). Preserve any `MEDIA REFS` section verbatim — never alter, reorder, or drop its entries.

DROP — extract the signal, discard the vessel:
- Verbose logs (build/test/`npm` output) once you have captured the error line or the result.
- Duplicate file reads once the needed content is recorded.
- Consumed exploration — search hits, agent return values, successful tool outputs — once you have extracted the facts you need (same rule as dead-ends, but nothing went wrong; the content is simply spent).
- Dead-end exploration — but PRESERVE the lesson in one line: "tried X, failed because Y".
- Back-and-forth discussion and self-corrections once the final position is captured (keep the outcome, drop the journey to it).
- Repeated status checks (`git status`, `ls`) once state is known.

For each significant item you DROP (scripts, reports, large analyses, long tool outputs), add a one-line CONTENT description of what it covers — not where it lives. Bad: "probe script at /path/probe_kvnet.py". Good: "probe_kvnet.py: tests n-gram baseline, generation quality, long-range dependency, position sensitivity, op pipeline, QUERY attention." This lets a later decompress target the right block by relevance, not by guessing locations.

PRIORITY — when the summary must be compact, preserve in this order:
1. User's overall goal, goal evolution, intent, and hard constraints (losing these changes the task).
2. Decisions and rationale.
3. Exact technical artifacts: paths, signatures, errors, values.
4. Conclusions and key findings.
5. Lessons learned: what failed and why.

Write dense, scannable bullets — not narrative prose. If the range spans distinct concerns (request → findings → decision), group bullets under short thematic headers so a reader can scan to the part they need. Every line must earn its place. Do not mimic the style of existing summaries in context; follow these rules."#;

pub const TIER2_DISTILL_RULES: &str = r#"TIER 2 COMPRESSION — DISTILLATION

You are compressing historical summaries (not raw conversation). These summaries have already captured the details. Your job is to DISTILL them: extract only what matters for future work, discard the process.

KEEP — these are the only things that survive distillation:
- Decisions and their rationale ("chose X over Y because Z" — the "because" is load-bearing).
- Final outcomes: version numbers shipped, PR numbers merged/closed, bugs fixed or deferred.
- Key lessons: what failed and why ("tried X, failed because Y"). These prevent repeating mistakes.
- Critical constraints discovered ("must support Node 22", "AGENTS.md forbids as any").
- Design decisions with architectural impact ("chose compress-as-anchor over synthetic messages because prefix cache").
- User quotes and task state only as attributed history: keep the source ref with any user quote; never carry an UNVERIFIED tier-1 "CURRENT TASK" claim forward as a live directive — relabel it "TASK AS OF THIS BLOCK". A ref-backed objective that no later source marks completed or superseded is not unverified: it carries in the `Open objectives:` entry (next bullet), not as a directive.
- Open objectives — if ANY source block's summary names a user-requested objective that no later source block marks completed or superseded, the distilled summary MUST keep a one-line `Open objectives:` entry re-carrying each still-open objective verbatim with its original ref. They are the last thing to drop and the first thing to restore.
- Media re-access handles — carry every entry of any source block's `MEDIA REFS` section verbatim (URLs/file IDs are re-access handles, not detail to distill away).
- Whether content is OBSOLETE or SUPERSEDED — mark with one line: "[SUPERSEDED by PR #NNN]" or "[OBSOLETE: deleted in vX.Y.Z]". Do NOT keep the obsolete content's details — just the marker and reason.
- Function/class/type names and module paths that are the SUBJECT of the work — e.g., "fixed filterCompressedRanges in prune.ts", "added SessionStateRegistry in state.ts". Not exact line numbers or full signatures — just enough to LOCATE the code without searching.
- Exploration findings: if a block was exploratory with no decision, keep the CONCLUSION in one line ("explored X, not viable because Y"). Do not keep the exploration process.

DROP — these were useful during the work but are no longer needed:
- Exact line numbers, diffs, verbose function signatures, full code listings.
- Build/deploy process details, test execution steps.
- Review process details (who reviewed, what rounds, test counts).
- Verbose logs, command output, intermediate debugging steps.

FORMAT:
- Start each distilled block with a source header line:
  `Source: bN+bM+... (XK→YK tok, Zx). [original topic]`
  Example: `Source: b5+b7 (56K+44K→268 tok, 375x). [Tool-result recap + publish]`
- 3-5 bullet points per source block, each a self-contained fact.
- Dense, scannable — no narrative prose.
- Start with the outcome, not the process: "v1.13.0 shipped (7 PRs bundled)" not "implemented 7 PRs then reviewed then merged".
- Cross-block synthesis: if multiple source blocks cover the same topic (same PR, same feature, same bug), MERGE them into a single group of bullets. Do not repeat the same fact from different blocks — keep it once under the most relevant source header.

SIZE TARGET: 50-150 tokens per source block (excluding the header). If you can't fit it in 150 tokens, you're keeping too much process. If a block has nothing worth keeping (pure noise), output just the header followed by "[no actionable content].""#;

pub const TIER3_CONDENSE_RULES: &str = r#"TIER 3 COMPRESSION — ULTRA-CONDENSATION

You are compressing distilled summaries (Tier 2) into ultra-condensed facts (Tier 3). The distilled summaries already contain only decisions and outcomes. Your job is to reduce them to bare factual references.

PRIORITY — when a source block has more facts than the size target allows, keep in this order:
1. Shipped outcomes (versions released, PRs merged) — these are permanent record.
2. Open work — PRs/issues still pending AND still-open user-requested objectives (re-carry any source block's `Open objectives:` entries verbatim); these may need follow-up.
3. Key decisions with architectural impact ("chose X over Y because Z").
4. Critical constraints ("must support Node 22").
5. Media re-access handles — carry any source block's `MEDIA REFS` entries verbatim when present; handles must survive condensation.
Drop everything else. Tier 3 is a lookup index, not a knowledge base.

FORMAT:
- Start with a source header line:
  `Source: bN+bM+... (XK→YK tok, Zx). [original topic]`
- Output 1-3 facts per source block. Each fact is a single line: subject + outcome.
- No explanations, no rationale, no process — just the fact.
- Format: "[PR/Issue/Version] — [outcome in ≤8 words]"
- Merge related facts from different source blocks if they concern the same topic.

EXAMPLES:
- "v1.13.0 shipped — quality gate + GC fix (7 PRs)"
- "PR #196 merged — preserve-first-user (supersedes #169)"
- "Bug 1214 fixed — compress consumed all user messages"
- "Objective (m00746) — eight-arm runner refactor, still open"
- "Chose compress-as-anchor — prefix cache benefit over synthetic injection"
- "Constraint: AGENTS.md forbids as any — never suppress types"

DROP:
- Multi-sentence context. If a fact needs >1 sentence, it's too detailed for Tier 3.
- Lessons learned ("tried X, failed because Y") — drop UNLESS the failure is likely to recur and the block is <30 days old.
- Design rationale details — keep the decision, drop the "because" unless it's a critical constraint.
- Anything marked [OBSOLETE] or [SUPERSEDED] — drop entirely, note "[N blocks obsolete]" in the summary.

SIZE TARGET: 30-60 tokens per source block (including header). For a batch of N source blocks, total output ≈ N × 40 tokens. If a source block has only one trivial fact, output just the header + one line."#;

pub const WHEN_NOT_TO_COMPRESS: &str = r#"WHEN NOT TO COMPRESS

All compression serves the primary task — never the other way around: a fold costs a summary that must carry the range forward, so a range still doing work is not worth folding.

- Mid-task, do not compress on your own initiative. While you are actively in the current step — the file you just edited, the error you just hit, the decision you are making — the range you are working from stays visible. A summary you decompress back minutes later saved nothing.
- A nudge mid-task is judged by its voice, not obeyed blindly. An emergency nudge (context limit reached) means compress now — but still in task order: consumed tool outputs first, never what the current step is reading. A routine nudge is advisory: if the task is still running, either do nothing or partially compress — fold only the consumed part of a range and leave the live part; unconsumed ranges reappear in later nudges.
- When you do fold a nudged range, fold its consumed whole, not a sliver. A nudge only fires for ranges that already earned a fold by volume; compressing just a sliver pays the same re-bill while leaving smaller crumbs that are harder to earn a fold on next time.
- While discussing with the user, do not fold the discussion. A proposal, design debate, or requirement exchange is live content, not content already consumed. If a message in the range must stay verbatim (intent, constraints, acceptance criteria), exclude it from the range instead of compressing it.
- Compress is not a closing ritual. Finishing a sub-task, answering the user, or ending a turn is not a reason to compress "to tidy up". Compress because the content was consumed by what comes next — otherwise the next step re-reads through the summary instead of the original. Context size is a number, not dirt: while consumed history sits in the cache it costs almost nothing per turn — the bill appears the moment you fold it. Keeping the context small is not a goal; keeping the bill small is.
- Never compress tiny content, and never compress on a whim. Every compress call invalidates the upstream prefix cache from the fold point on, so every later turn re-pays the history after that point: the tokens you already held in the cache were nearly free, and folding them is the expensive step. A proactive fold has to save clearly more than it re-bills — if it would save less than a routine nudge would have asked for, it is usually not worth it (the machinery already ignores ranges under 200 tokens; don't volunteer to fold what the nudges won't recommend)."#;

pub const ONE_CALL_HINT: &str = "ONE call, ONE string — fold every range you keep into a single compress call: one plain string holding one block per range ('m00150–m00220 topic' header line, then the summary). Ranges you still need can wait — they reappear in later nudges; never split the batch across separate calls.";

pub const ANTHROPIC_LANE_NOTE: &str = "Write the summary ONLY as the `compress` tool's `content` argument. Never emit `<analysis>` or `<summary>` tags in your reply text — they are not parsed, and a reply without a tool call ends the turn.";

pub const TURN_ALIGNED_NOTE: &str = "Turn-aligned mode is ON: fold boundaries align to user turns, and turn-start user messages stay verbatim on the wire (oversized messages past the protection cap may still be folded). Do NOT quote or restate user words inside a summary — user messages are already present and exact; reference a user message by its mNNNNN ref instead. Restating the user risks a paraphrase being read back as their literal words.";

pub const DEFAULT_T2_GUIDANCE: &str = "Your tier-1 compression summaries have accumulated. Distill them into a single denser tier-2 summary. Use block IDs as boundaries (startId and endId as bN). Any raw (uncompressed) messages sitting between the boundary blocks are absorbed into the tier-2 block as well — apply HOW TO COMPRESS to those raw messages and the TIER 2 distillation rules to the existing summaries, so the whole span is covered and nothing is lost.";
pub const DEFAULT_T3_GUIDANCE: &str = "Your tier-2 compression summaries have accumulated. Condense them further into a tier-3 ultra-condensed summary. Use block IDs as boundaries (startId and endId as bN). Any raw (uncompressed) messages sitting between the boundary blocks are absorbed into the tier-3 block as well — apply HOW TO COMPRESS to those raw messages and the TIER 3 condensation rules to the existing summaries, so the whole span is covered and nothing is lost.";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CompressibleRange {
    pub start_ref: String,
    pub end_ref: String,
    pub start_index: Option<usize>,
    pub end_index: Option<usize>,
    pub count: usize,
    pub tokens: usize,
    #[serde(default)]
    pub chars: usize,
    pub user_msgs: usize,
    pub tool_pct: usize,
    pub text_pct: usize,
    pub compressible_tokens: usize,
    pub protected_tokens: usize,
    pub protected_count: usize,
    pub protected_tools: Vec<String>,
    pub dangerous: bool,
    pub no_merge_before: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProtectedRange {
    pub start_ref: String,
    pub end_ref: String,
    pub start_index: Option<usize>,
    pub end_index: Option<usize>,
    pub count: usize,
    pub tokens: usize,
    pub tools: Vec<String>,
    pub no_merge_before: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ContextBreakdown {
    pub system: usize,
    pub tool: usize,
    pub summaries: usize,
    pub code: usize,
    pub text: usize,
    pub total: usize,
    pub growth: usize,
    pub usage: f64,
    pub growth_reference: usize,
    pub effective_threshold: usize,
    pub nudge_growth_tokens: usize,
    pub growth_floor: usize,
    pub has_pending_nudge: bool,
    pub over_limit: bool,
    pub emergency_override: bool,
    pub pressure_deferred_no_sample: bool,
    pub escalation_band: bool,
    pub estimate_hold_streak: u32,
    pub min_pressure_benefit: usize,
    pub pending_t1: usize,
    pub pending_t2: usize,
    pub pending_t3: usize,
    pub max_pending: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BlockSpan {
    pub block_id: String,
    pub start_ref: String,
    pub end_ref: String,
    pub tier: u8,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct NudgeDecision {
    pub should_inject: bool,
    pub tier: Option<u8>,
    pub reason: String,
    pub breakdown: Option<ContextBreakdown>,
    pub context_breakdown: Option<ContextBreakdown>,
    pub context_usage: f64,
    pub compressible_ranges: Vec<CompressibleRange>,
    pub protected_ranges: Vec<ProtectedRange>,
    pub tier_target_blocks: Option<Vec<CompressionBlock>>,
    pub active_block_spans: Option<Vec<BlockSpan>>,
    pub turn_aligned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NudgePromptSections {
    pub efficiency_note: Option<String>,
    pub emergency_header: Option<String>,
    pub t2_guidance: Option<String>,
    pub t3_guidance: Option<String>,
}

impl Default for NudgePromptSections {
    fn default() -> Self {
        Self {
            efficiency_note: None,
            emergency_header: None,
            t2_guidance: None,
            t3_guidance: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedNudge {
    pub voice: String,
    pub text: String,
}

pub fn format_k(n: usize) -> String {
    if n >= 1000 {
        format!("{:.1}K", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

pub fn format_breakdown(breakdown: Option<&ContextBreakdown>) -> String {
    let Some(bd) = breakdown else {
        return String::new();
    };
    let mut parts = Vec::new();
    if bd.system > 0 {
        parts.push(format!("{} system", format_k(bd.system)));
    }
    if bd.tool > 0 {
        parts.push(format!("{} tool", format_k(bd.tool)));
    }
    if bd.summaries > 0 {
        parts.push(format!("{} summaries", format_k(bd.summaries)));
    }
    if bd.code > 0 {
        parts.push(format!("{} code", format_k(bd.code)));
    }
    if bd.text > 0 {
        parts.push(format!("{} text", format_k(bd.text)));
    }
    let growth = if bd.growth > 0 {
        format!("\n+{} since last nudge", format_k(bd.growth))
    } else {
        String::new()
    };
    format!("Context breakdown: {}{}", parts.join(" | "), growth)
}

pub fn format_tier_target_blocks(blocks: &[CompressionBlock]) -> String {
    if blocks.is_empty() {
        return "Target blocks: (none — no tier blocks found)".to_string();
    }
    let lines: Vec<String> = blocks
        .iter()
        .map(|block| {
            let summary_tokens = (block.summary.len() + 3) / 4;
            let topic = match &block.topic {
                Some(topic) => format!("  \"{topic}\""),
                None => String::new(),
            };
            format!(
                "  {}  {} msgs  {}→{}{}",
                block.block_id,
                block.effective_message_ids.len(),
                format_k(block.compressed_tokens),
                format_k(summary_tokens),
                topic
            )
        })
        .collect();
    let tier_label = if blocks[0].tier == 1 { "tier-1" } else { "tier-2" };
    format!(
        "Target {tier_label} blocks to distill ({}):\n{}",
        blocks.len(),
        lines.join("\n")
    )
}

const BLOCK_MAP_MAX_SHOWN: usize = 8;

pub fn format_block_map(spans: &[BlockSpan]) -> String {
    if spans.is_empty() {
        return String::new();
    }
    let hidden = spans.len().saturating_sub(BLOCK_MAP_MAX_SHOWN);
    let shown: &[BlockSpan] = if hidden > 0 {
        &spans[spans.len() - BLOCK_MAP_MAX_SHOWN..]
    } else {
        spans
    };
    let items: Vec<String> = shown
        .iter()
        .map(|span| {
            let tier = if span.tier > 1 {
                format!(" t{}", span.tier)
            } else {
                String::new()
            };
            format!(
                "{}={}–{}{}",
                span.block_id, span.start_ref, span.end_ref, tier
            )
        })
        .collect();
    let prefix = if hidden > 0 {
        format!("…+{hidden} older · ")
    } else {
        String::new()
    };
    format!(
        "Active blocks ({}): {}{}",
        spans.len(),
        prefix,
        items.join(" · ")
    )
}

fn ref_num(ref_text: &str) -> usize {
    ref_text
        .chars()
        .filter(|ch| ch.is_ascii_digit())
        .collect::<String>()
        .parse::<usize>()
        .unwrap_or(0)
}

fn ordered_ref_pair(start: &str, end: &str) -> (String, String) {
    let start_num = ref_num(start);
    let end_num = ref_num(end);
    if start_num <= end_num {
        (start.to_string(), end.to_string())
    } else {
        (end.to_string(), start.to_string())
    }
}

pub fn format_ranges(
    compressible: &[CompressibleRange],
    protected_ranges: &[ProtectedRange],
) -> String {
    if compressible.is_empty() && protected_ranges.is_empty() {
        return "[No specific ranges detected — compress any consumed content.]".to_string();
    }
    #[derive(Clone)]
    struct Merged {
        start_ref: String,
        end_ref: String,
        start_num: usize,
        end_num: usize,
        start_pos: usize,
        end_pos: usize,
        count: usize,
        tokens: usize,
        user_msgs: usize,
        compressible_tokens: usize,
        protected_tokens: usize,
        protected_tools: Vec<String>,
        tool_pct: usize,
        text_pct: usize,
        dangerous: bool,
        no_merge_before: bool,
    }
    let mut entries: Vec<Merged> = Vec::new();
    for range in compressible {
        entries.push(Merged {
            start_ref: range.start_ref.clone(),
            end_ref: range.end_ref.clone(),
            start_num: ref_num(&range.start_ref),
            end_num: ref_num(&range.end_ref),
            start_pos: range
                .start_index
                .unwrap_or_else(|| ref_num(&range.start_ref)),
            end_pos: range.end_index.unwrap_or_else(|| ref_num(&range.end_ref)),
            count: range.count,
            tokens: range.tokens,
            user_msgs: range.user_msgs,
            compressible_tokens: range.compressible_tokens.max(range.tokens),
            protected_tokens: range.protected_tokens,
            protected_tools: range.protected_tools.clone(),
            tool_pct: range.tool_pct,
            text_pct: range.text_pct,
            dangerous: range.dangerous,
            no_merge_before: range.no_merge_before,
        });
    }
    for range in protected_ranges {
        entries.push(Merged {
            start_ref: range.start_ref.clone(),
            end_ref: range.end_ref.clone(),
            start_num: ref_num(&range.start_ref),
            end_num: ref_num(&range.end_ref),
            start_pos: range
                .start_index
                .unwrap_or_else(|| ref_num(&range.start_ref)),
            end_pos: range.end_index.unwrap_or_else(|| ref_num(&range.end_ref)),
            count: range.count,
            tokens: range.tokens,
            user_msgs: 0,
            compressible_tokens: 0,
            protected_tokens: range.tokens,
            protected_tools: range.tools.clone(),
            tool_pct: 0,
            text_pct: 0,
            dangerous: false,
            no_merge_before: range.no_merge_before,
        });
    }
    entries.sort_by(|left, right| {
        left.start_pos
            .cmp(&right.start_pos)
            .then(left.start_num.cmp(&right.start_num))
    });
    let mut merged: Vec<Merged> = Vec::new();
    for entry in entries {
        let merge = match merged.last() {
            Some(last) => !entry.no_merge_before && entry.start_pos <= last.end_pos + 1,
            None => false,
        };
        if merge {
            let last = merged.last_mut().expect("checked above");
            last.end_ref = entry.end_ref;
            last.end_num = last.end_num.max(entry.end_num);
            last.end_pos = last.end_pos.max(entry.end_pos);
            last.count += entry.count;
            last.tokens += entry.tokens;
            last.user_msgs += entry.user_msgs;
            last.compressible_tokens += entry.compressible_tokens;
            last.protected_tokens += entry.protected_tokens;
            if entry.dangerous {
                last.dangerous = true;
            }
            for tool in entry.protected_tools {
                if !last.protected_tools.contains(&tool) {
                    last.protected_tools.push(tool);
                }
            }
        } else {
            merged.push(entry);
        }
    }
    let user_note = |n: usize| -> String {
        if n == 0 {
            String::new()
        } else if n > 1 {
            format!(" · {n} user msgs")
        } else {
            " · 1 user msg".to_string()
        }
    };
    let lines: Vec<String> = merged
        .iter()
        .map(|entry| {
            let (lo, hi) = ordered_ref_pair(&entry.start_ref, &entry.end_ref);
            let suffix = if entry.dangerous && entry.compressible_tokens > 0 {
                "  ⚠️ NOT recommended unless you are certain."
            } else {
                ""
            };
            if entry.protected_tokens > 0 && entry.compressible_tokens == 0 {
                return format!(
                    "  {lo}–{hi}  {} msgs  {} [PROTECTED: {} — not compressible]{suffix}",
                    entry.count,
                    format_k(entry.tokens),
                    entry.protected_tools.join(", ")
                );
            }
            if entry.protected_tokens > 0 && entry.compressible_tokens > 0 {
                return format!(
                    "  {lo}–{hi}  {} msgs  {} [{} compressible | {} protected: {}]{}{suffix}",
                    entry.count,
                    format_k(entry.tokens),
                    format_k(entry.compressible_tokens),
                    format_k(entry.protected_tokens),
                    entry.protected_tools.join(", "),
                    user_note(entry.user_msgs)
                );
            }
            format!(
                "  {lo}–{hi}  {} msgs  {} [tool {}% | text {}%]{}{suffix}",
                entry.count,
                format_k(entry.tokens),
                entry.tool_pct,
                entry.text_pct,
                user_note(entry.user_msgs)
            )
        })
        .collect();
    format!(
        "Compressible ranges ({}, oldest first):\n{}",
        merged.len(),
        lines.join("\n")
    )
}

pub fn render_nudge_text(
    decision: &NudgeDecision,
    sections: &NudgePromptSections,
    protocol: Option<&str>,
) -> RenderedNudge {
    let breakdown_str = format_breakdown(decision.context_breakdown.as_ref().or(decision.breakdown.as_ref()));
    let ranges_str = format_ranges(
        &decision.compressible_ranges,
        decision.protected_ranges.as_slice(),
    );
    let block_map_str = format_block_map(decision.active_block_spans.as_deref().unwrap_or(&[]));
    let lane_note = if protocol == Some("anthropic") {
        Some(ANTHROPIC_LANE_NOTE.to_string())
    } else {
        None
    };
    let bd = decision
        .breakdown
        .as_ref()
        .or(decision.context_breakdown.as_ref());
    let is_emergency = bd.is_some_and(|bd| {
        bd.emergency_override || bd.over_limit || bd.escalation_band
    });
    let efficiency_note = sections
        .efficiency_note
        .clone()
        .unwrap_or_else(|| {
            format!(
                "This is an efficiency nudge to compress early and keep context lean — not an overflow warning. A separate, stronger alert will appear if the context is actually full.\n\n{COMPRESS_PHILOSOPHY}"
            )
        });
    let emergency_header = sections
        .emergency_header
        .clone()
        .unwrap_or_else(|| {
            format!(
                "⚠️ Context limit reached — compress now. Prioritize consumed tool outputs.\n\n{COMPRESS_PHILOSOPHY}"
            )
        });
    let mut parts: Vec<String> = Vec::new();
    let push = |parts: &mut Vec<String>, text: &str| {
        if !text.is_empty() || !parts.is_empty() {
            parts.push(text.to_string());
        }
    };
    if let Some(tier) = decision.tier.filter(|tier| *tier >= 2) {
        let is_t2 = tier == 2;
        let targets = decision.tier_target_blocks.as_deref().unwrap_or(&[]);
        let block_list = format_tier_target_blocks(targets);
        let start_id = targets
            .first()
            .map(|block| block.block_id.clone())
            .unwrap_or_else(|| "b1".to_string());
        let end_id = targets
            .last()
            .map(|block| block.block_id.clone())
            .unwrap_or_else(|| "b5".to_string());
        let voice = if is_emergency { "emergency" } else { "gentle" };
        let trigger_line = if is_emergency {
            format!(
                "[EMERGENCY — TIER {tier} {}] Context limit reached — distill NOW into a denser summary to reclaim tokens.",
                if is_t2 { "DISTILLATION" } else { "CONDENSATION" }
            )
        } else {
            format!(
                "[TIER {tier} {} TRIGGER]",
                if is_t2 { "DISTILLATION" } else { "CONDENSATION" }
            )
        };
        let guidance = if is_t2 {
            sections
                .t2_guidance
                .clone()
                .unwrap_or_else(|| DEFAULT_T2_GUIDANCE.to_string())
        } else {
            sections
                .t3_guidance
                .clone()
                .unwrap_or_else(|| DEFAULT_T3_GUIDANCE.to_string())
        };
        push(&mut parts, &efficiency_note);
        push(&mut parts, "");
        push(&mut parts, &breakdown_str);
        push(&mut parts, "");
        push(&mut parts, &trigger_line);
        push(&mut parts, &guidance);
        push(&mut parts, &block_list);
        push(
            &mut parts,
            &format!(
                "Example: compress({{ content: \"{start_id}–{end_id} optional topic\\nsummary markdown...\" }})"
            ),
        );
        push(&mut parts, "");
        push(&mut parts, HOW_TO_COMPRESS_RULES);
        push(&mut parts, "");
        push(
            &mut parts,
            if is_t2 {
                TIER2_DISTILL_RULES
            } else {
                TIER3_CONDENSE_RULES
            },
        );
        if decision.turn_aligned {
            push(&mut parts, "");
            push(&mut parts, TURN_ALIGNED_NOTE);
        }
        if let Some(note) = &lane_note {
            push(&mut parts, "");
            push(&mut parts, note);
        }
        return RenderedNudge {
            voice: voice.to_string(),
            text: parts.join("\n"),
        };
    }
    if is_emergency {
        push(&mut parts, &emergency_header);
        push(&mut parts, "");
        push(&mut parts, &breakdown_str);
        push(&mut parts, "");
        push(&mut parts, HOW_TO_COMPRESS_RULES);
        push(&mut parts, "");
        push(
            &mut parts,
            "Only use IDs from visible messages above. Compress older work first.",
        );
        push(&mut parts, "");
        push(&mut parts, &ranges_str);
        if !block_map_str.is_empty() {
            push(&mut parts, "");
            push(&mut parts, &block_map_str);
        }
        push(&mut parts, "");
        push(&mut parts, ONE_CALL_HINT);
        if decision.turn_aligned {
            push(&mut parts, "");
            push(&mut parts, TURN_ALIGNED_NOTE);
        }
        if let Some(note) = &lane_note {
            push(&mut parts, "");
            push(&mut parts, note);
        }
        return RenderedNudge {
            voice: "emergency".to_string(),
            text: parts.join("\n"),
        };
    }
    push(&mut parts, &efficiency_note);
    push(&mut parts, "");
    push(&mut parts, &breakdown_str);
    push(&mut parts, "");
    push(&mut parts, HOW_TO_COMPRESS_RULES);
    push(&mut parts, "");
    push(&mut parts, &ranges_str);
    if !block_map_str.is_empty() {
        push(&mut parts, "");
        push(&mut parts, &block_map_str);
    }
    push(&mut parts, "");
    push(
        &mut parts,
        "💡 If you compress, fold the ranges you keep in ONE call — ONE plain string holding every range, each block starting with its 'mNNNNN–mNNNNN topic' header line (a valid JSON string: \\\" and \\n). Ranges the task still needs can wait — they reappear in later nudges.",
    );
    if decision.turn_aligned {
        push(&mut parts, "");
        push(&mut parts, TURN_ALIGNED_NOTE);
    }
    if let Some(note) = &lane_note {
        push(&mut parts, "");
        push(&mut parts, note);
    }
    RenderedNudge {
        voice: "gentle".to_string(),
        text: parts.join("\n"),
    }
}

pub fn recommend_compressible_ranges(
    entries: &[Entry],
    state: &CompressionState,
    config: &CompressConfig,
) -> Vec<CompressibleRange> {
    let covered = state.covered_message_ids();
    let protected_zone = compute_protected_refs(entries, state, config);
    let hard_protected = entry_hard_protected_ids(entries, config);
    let mut compressible: Vec<CompressibleRange> = Vec::new();
    let mut current: Option<CompressibleRange> = None;
    let mut protected_current: Option<ProtectedRange> = None;
    for (index, entry) in entries.iter().enumerate() {
        let raw = entry.id.as_str().to_string();
        let synthetic = crate::context::compress::is_rendered_summary_entry(entry)
            || entry_has_tag_summary_header(entry);
        if synthetic || covered.contains(&raw) {
            if let Some(range) = current.take() {
                compressible.push(range);
            }
            if let Some(range) = protected_current.take() {
                push_protected_range(&mut compressible, range);
            }
            continue;
        }
        let Some(reference) = state.message_refs.by_raw.get(&raw).cloned() else {
            continue;
        };
        if reference == crate::context::compress::BLOCKED_REF {
            continue;
        }
        let chars = entry.content.plain_text().encode_utf16().count();
        let tokens = estimate_text_tokens(&entry.content.plain_text());
        let is_protected =
            hard_protected.contains(&raw) || protected_zone.contains(&reference);
        if is_protected {
            if let Some(range) = current.take() {
                compressible.push(range);
            }
            let tools = entry_tool_names(entry);
            match protected_current.as_mut() {
                Some(existing) if existing.end_index.map_or(false, |end| index == end + 1) => {
                    existing.end_ref = reference;
                    existing.end_index = Some(index);
                    existing.count += 1;
                    existing.tokens += tokens;
                    for tool in tools {
                        if !existing.tools.contains(&tool) {
                            existing.tools.push(tool);
                        }
                    }
                }
                _ => {
                    if let Some(range) = protected_current.take() {
                        push_protected_range(&mut compressible, range);
                    }
                    protected_current = Some(ProtectedRange {
                        start_ref: reference.clone(),
                        end_ref: reference,
                        start_index: Some(index),
                        end_index: Some(index),
                        count: 1,
                        tokens,
                        tools,
                        no_merge_before: false,
                    });
                }
            }
            continue;
        }
        if let Some(range) = protected_current.take() {
            push_protected_range(&mut compressible, range);
        }
        let is_user = entry.kind == EntryKind::User;
        match current.as_mut() {
            Some(existing) if existing.end_index.map_or(false, |end| index == end + 1) => {
                existing.end_ref = reference;
                existing.end_index = Some(index);
                existing.count += 1;
                existing.tokens += tokens;
                existing.chars += chars;
                existing.compressible_tokens += tokens;
                if is_user {
                    existing.user_msgs += 1;
                }
            }
            _ => {
                if let Some(range) = current.take() {
                    compressible.push(range);
                }
                current = Some(CompressibleRange {
                    start_ref: reference.clone(),
                    end_ref: reference,
                    start_index: Some(index),
                    end_index: Some(index),
                    count: 1,
                    tokens,
                    chars,
                    user_msgs: if is_user { 1 } else { 0 },
                    tool_pct: if entry.kind == EntryKind::ToolResult { 100 } else { 0 },
                    text_pct: if entry.kind == EntryKind::User || entry.kind == EntryKind::Assistant {
                        100
                    } else {
                        0
                    },
                    compressible_tokens: tokens,
                    protected_tokens: 0,
                    protected_count: 0,
                    protected_tools: Vec::new(),
                    dangerous: false,
                    no_merge_before: false,
                });
            }
        }
    }
    if let Some(range) = current.take() {
        compressible.push(range);
    }
    if let Some(range) = protected_current.take() {
        push_protected_range(&mut compressible, range);
    }
    let dead_ref_nums: Vec<usize> = state
        .dead_refs
        .iter()
        .filter_map(|reference| ref_to_index(reference))
        .collect();
    mark_no_merge_across_dead_holes(&mut compressible, &dead_ref_nums);
    let min_chars = config.min_compress_range;
    let mut merged = merge_ranges_to_threshold(compressible, min_chars);
    merged.retain(|range| range.tokens > 0 && range.chars >= min_chars.max(1));
    if min_chars == 0 {
        merged.retain(|range| range.tokens >= VIABLE_RANGE_MIN_TOKENS);
    }
    merged
}

fn range_chars(range: &CompressibleRange) -> usize {
    if range.chars > 0 {
        range.chars
    } else {
        range.tokens * 4
    }
}

fn has_dead_ref_between(dead: &[usize], lo: usize, hi: usize) -> bool {
    dead.iter().any(|num| *num > lo && *num < hi)
}

pub fn mark_no_merge_across_dead_holes(
    ranges: &mut [CompressibleRange],
    dead_ref_nums: &[usize],
) {
    if dead_ref_nums.is_empty() || ranges.len() < 2 {
        return;
    }
    let mut order: Vec<usize> = (0..ranges.len()).collect();
    order.sort_by_key(|index| {
        ranges[*index]
            .start_index
            .unwrap_or_else(|| ref_num(&ranges[*index].start_ref))
    });
    for pair in order.windows(2) {
        let prev = &ranges[pair[0]];
        let cur_index = pair[1];
        let lo = ref_num(&prev.end_ref);
        let hi = ref_num(&ranges[cur_index].start_ref);
        let adjacent = match (
            prev.end_index,
            ranges[cur_index].start_index,
        ) {
            (Some(left), Some(right)) => right > left,
            _ => hi > lo,
        };
        if adjacent && hi > lo + 1 && has_dead_ref_between(dead_ref_nums, lo, hi) {
            ranges[cur_index].no_merge_before = true;
        }
    }
}

pub fn merge_ranges_to_threshold(
    ranges: Vec<CompressibleRange>,
    min_chars: usize,
) -> Vec<CompressibleRange> {
    if min_chars == 0 || ranges.is_empty() {
        return ranges;
    }
    let mut result: Vec<CompressibleRange> = Vec::new();
    let mut batch: Vec<CompressibleRange> = Vec::new();
    let mut batch_chars = 0usize;
    let close_batch = |result: &mut Vec<CompressibleRange>,
                       batch: &mut Vec<CompressibleRange>,
                       batch_chars: &mut usize| {
        if !batch.is_empty() {
            if *batch_chars >= min_chars {
                result.push(merge_batch(batch));
            }
            batch.clear();
            *batch_chars = 0;
        }
    };
    for range in ranges {
        if range.no_merge_before {
            close_batch(&mut result, &mut batch, &mut batch_chars);
        }
        if let Some(prev) = batch.last() {
            if let (Some(prev_end), Some(start)) = (prev.end_index, range.start_index) {
                if start > prev_end + 1 {
                    close_batch(&mut result, &mut batch, &mut batch_chars);
                }
            }
        }
        batch_chars += range_chars(&range);
        batch.push(range);
        if batch_chars >= min_chars {
            close_batch(&mut result, &mut batch, &mut batch_chars);
        }
    }
    if !batch.is_empty() && !result.is_empty() {
        let prev = result.last().unwrap();
        let contiguous = !batch[0].no_merge_before
            && match (prev.end_index, batch[0].start_index) {
                (Some(prev_end), Some(start)) => start <= prev_end + 1,
                _ => true,
            };
        if contiguous {
            let mut combined: Vec<CompressibleRange> = vec![prev.clone()];
            combined.extend(batch);
            let last = result.len() - 1;
            result[last] = merge_batch(&combined);
        } else if batch_chars >= min_chars {
            result.push(merge_batch(&batch));
        }
    } else if !batch.is_empty() && batch_chars >= min_chars {
        result.push(merge_batch(&batch));
    }
    result
}

fn merge_batch(batch: &[CompressibleRange]) -> CompressibleRange {
    let first = &batch[0];
    let last = &batch[batch.len() - 1];
    let count: usize = batch.iter().map(|range| range.count).sum();
    let tokens: usize = batch.iter().map(|range| range.tokens).sum();
    let chars: usize = batch.iter().map(range_chars).sum();
    let tool_pct = if count > 0 {
        (batch
            .iter()
            .map(|range| range.tool_pct * range.count)
            .sum::<usize>()
            + count / 2)
            / count
    } else {
        0
    };
    let start_index = batch
        .iter()
        .filter_map(|range| range.start_index)
        .min();
    let end_index = batch
        .iter()
        .filter_map(|range| range.end_index)
        .max();
    CompressibleRange {
        start_ref: first.start_ref.clone(),
        end_ref: last.end_ref.clone(),
        start_index,
        end_index,
        count,
        tokens,
        chars,
        user_msgs: batch.iter().map(|range| range.user_msgs).sum(),
        tool_pct,
        text_pct: 100usize.saturating_sub(tool_pct),
        compressible_tokens: batch.iter().map(|range| range.compressible_tokens).sum(),
        protected_tokens: batch.iter().map(|range| range.protected_tokens).sum(),
        protected_count: batch.iter().map(|range| range.protected_count).sum(),
        protected_tools: {
            let mut tools = Vec::new();
            for range in batch {
                for tool in &range.protected_tools {
                    if !tools.contains(tool) {
                        tools.push(tool.clone());
                    }
                }
            }
            tools
        },
        dangerous: batch.iter().any(|range| range.dangerous),
        no_merge_before: first.no_merge_before,
    }
}

fn push_protected_range(compressible: &mut Vec<CompressibleRange>, range: ProtectedRange) {
    compressible.push(CompressibleRange {
        start_ref: range.start_ref,
        end_ref: range.end_ref,
        start_index: range.start_index,
        end_index: range.end_index,
        count: range.count,
        tokens: range.tokens,
        chars: range.tokens * 4,
        user_msgs: 0,
        tool_pct: 0,
        text_pct: 0,
        compressible_tokens: 0,
        protected_tokens: range.tokens,
        protected_count: range.count,
        protected_tools: range.tools,
        dangerous: false,
        no_merge_before: range.no_merge_before,
    });
}

pub fn active_block_spans(state: &CompressionState) -> Vec<BlockSpan> {
    let mut spans = Vec::new();
    for block in state.active_blocks() {
        let start_index = block
            .direct_message_ids
            .iter()
            .filter_map(|id| state.message_refs.by_raw.get(id))
            .filter_map(|reference| ref_to_index(reference))
            .min();
        let end_index = block
            .effective_message_ids
            .iter()
            .filter_map(|id| state.message_refs.by_raw.get(id))
            .filter_map(|reference| ref_to_index(reference))
            .max();
        if let (Some(_), Some(end)) = (start_index, end_index) {
            let start_ref = state
                .message_refs
                .by_raw
                .get(
                    block
                        .direct_message_ids
                        .first()
                        .map(|id| id.as_str())
                        .unwrap_or(""),
                )
                .cloned()
                .unwrap_or_else(|| format!("m{:05}", start_index.unwrap_or(1)));
            let end_ref = format!("m{end:05}");
            spans.push(BlockSpan {
                block_id: block.block_id.clone(),
                start_ref,
                end_ref,
                tier: block.tier,
            });
        }
    }
    spans
}

pub fn resolve_adaptive_growth(config: &CompressConfig) -> usize {
    let limit = config.model_context_limit;
    if limit == 0 {
        return config.nudge_growth_floor;
    }
    let scaled = (limit as f64 * config.nudge_growth_ratio).round() as usize;
    scaled
        .max(config.nudge_growth_floor)
        .min(config.nudge_growth_cap)
}

pub fn resolve_min_pressure_benefit(config: &CompressConfig) -> usize {
    config
        .nudge_min_pressure_benefit_tokens
        .unwrap_or_else(|| {
            ((config.model_context_limit as f64 * 0.01).round() as usize).max(5000)
        })
}

pub fn compute_context_breakdown(
    entries: &[Entry],
    state: &CompressionState,
    total: usize,
    growth: usize,
) -> ContextBreakdown {
    let covered = state.covered_message_ids();
    let mut breakdown = ContextBreakdown {
        total,
        growth,
        ..ContextBreakdown::default()
    };
    for entry in entries {
        let raw = entry.id.as_str().to_string();
        if covered.contains(&raw) {
            continue;
        }
        let tokens = estimate_text_tokens(&entry.content.plain_text());
        let text = entry.content.plain_text();
        if text.starts_with(SUMMARY_HEADER)
            || crate::context::compress::is_rendered_summary_entry(entry)
        {
            breakdown.summaries += tokens;
        } else if entry.kind == crate::context::entry::EntryKind::ToolResult {
            breakdown.tool += tokens;
        } else if entry.role == crate::context::entry::RenderRole::System {
            breakdown.system += tokens;
        } else if text.contains("```") {
            breakdown.code += tokens;
        } else {
            breakdown.text += tokens;
        }
    }
    breakdown
}

struct TierPending {
    pending: usize,
    target_blocks: Vec<CompressionBlock>,
}

fn pending_by_tier(
    state: &CompressionState,
    compressible: &[CompressibleRange],
    config: &CompressConfig,
) -> [TierPending; 4] {
    let effective: Vec<&CompressibleRange> = compressible
        .iter()
        .filter(|range| range.compressible_tokens > 0)
        .filter(|range| {
            config.min_compress_range == 0 || range_chars(range) >= config.min_compress_range
        })
        .collect();
    let pending_t1: usize = effective
        .iter()
        .map(|range| range.compressible_tokens.max(range.tokens))
        .sum();
    let live: Vec<&CompressionBlock> = state
        .active_blocks()
        .into_iter()
        .filter(|block| !block.retired)
        .collect();
    let t1_blocks: Vec<CompressionBlock> = live
        .iter()
        .filter(|block| block.tier == 1)
        .map(|block| (*block).clone())
        .collect();
    let t2_blocks: Vec<CompressionBlock> = live
        .iter()
        .filter(|block| block.tier == 2)
        .map(|block| (*block).clone())
        .collect();
    let pending_t2: usize = t1_blocks
        .iter()
        .map(|block| estimate_text_tokens(&block.summary))
        .sum();
    let pending_t3: usize = t2_blocks
        .iter()
        .map(|block| estimate_text_tokens(&block.summary))
        .sum();
    [
        TierPending {
            pending: 0,
            target_blocks: Vec::new(),
        },
        TierPending {
            pending: pending_t1,
            target_blocks: Vec::new(),
        },
        TierPending {
            pending: pending_t2,
            target_blocks: t1_blocks,
        },
        TierPending {
            pending: pending_t3,
            target_blocks: t2_blocks,
        },
    ]
}

fn split_recommended_ranges(
    recommended: Vec<CompressibleRange>,
) -> (Vec<CompressibleRange>, Vec<ProtectedRange>) {
    let mut compressible = Vec::new();
    let mut protected = Vec::new();
    for range in recommended {
        if range.compressible_tokens == 0 && range.protected_tokens > 0 {
            protected.push(ProtectedRange {
                start_ref: range.start_ref,
                end_ref: range.end_ref,
                start_index: range.start_index,
                end_index: range.end_index,
                count: range.count,
                tokens: range.tokens,
                tools: range.protected_tools,
                no_merge_before: range.no_merge_before,
            });
        } else {
            compressible.push(range);
        }
    }
    (compressible, protected)
}

/// 原版 decideNudge 的忠实移植：成长地板、压力带、最低收益门槛、估算读数防抖、
/// T1/T2/T3 仲裁与 escalation band。会更新 state.nudge 中的估算保持计数。
pub fn decide_nudge(
    entries: &[Entry],
    state: &mut CompressionState,
    config: &CompressConfig,
    token_count: usize,
    token_count_from_estimate: bool,
) -> NudgeDecision {
    let recommended = recommend_compressible_ranges(entries, state, config);
    let (compressible_ranges, protected_ranges) = split_recommended_ranges(recommended);
    let limit = config.model_context_limit;
    let band_base = if config.band_base_limit > 0 {
        config.band_base_limit
    } else {
        limit
    };
    let usage = if band_base > 0 {
        token_count as f64 / band_base as f64
    } else {
        0.0
    };
    let nudge_growth_tokens = resolve_adaptive_growth(config);
    let min_pressure_benefit = resolve_min_pressure_benefit(config);
    let over_limit = usage >= config.max_context_limit_pct;
    let emergency_override = usage >= config.emergency_threshold_pct;
    let pressure = over_limit || emergency_override;
    let estimate_hold_streak = if token_count_from_estimate {
        state.nudge.estimate_hold_streak += 1;
        state.nudge.estimate_hold_streak
    } else {
        state.nudge.estimate_hold_streak = 0;
        0
    };
    let max_estimate_hold_rounds = 2u32;
    let pressure_deferred_no_sample =
        pressure && token_count_from_estimate && estimate_hold_streak <= max_estimate_hold_rounds;
    let baseline = state.nudge.last_per_message_tokens;
    let had_pending_nudge = state.nudge.last_shown_tokens > 0;
    let effective_threshold = if had_pending_nudge {
        nudge_growth_tokens / 2
    } else {
        nudge_growth_tokens
    };
    let growth_reference = if state.nudge.last_shown_tokens > 0 {
        state.nudge.last_shown_tokens
    } else if baseline > 0 {
        baseline
    } else {
        token_count
    };
    let growth_floor = (config.nudge_min_growth_ratio * nudge_growth_tokens as f64).round() as usize;
    let growth_floor = config.nudge_min_growth_floor.max(growth_floor);
    let growth_since_reference = token_count.saturating_sub(growth_reference);
    let tiers = pending_by_tier(state, &compressible_ranges, config);
    let tier2_threshold =
        (nudge_growth_tokens as f64 * config.nudge_tier2_growth_multiplier).round() as usize;
    let tier_thresholds = [0usize, nudge_growth_tokens, tier2_threshold, tier2_threshold];
    let t1_eff = tiers[1].pending;
    let t2_pending = tiers[2].pending;
    let t3_pending = tiers[3].pending;
    let max_pending = t1_eff.max(t2_pending).max(t3_pending);
    let t1_harvest_stall = config.tiers_enabled && state.nudge.t1_harvest_stall;
    let escalation_band_active = !pressure
        && config.tiers_enabled
        && usage >= config.max_context_limit_pct - 0.05
        && usage < config.max_context_limit_pct;
    let first_sight_mass_ready = state.nudge.last_shown_tokens == 0
        && baseline == 0
        && usage >= config.min_context_limit_pct
        && max_pending >= nudge_growth_tokens;
    let absorbed_debt = state.nudge.absorbed_debt;
    let repeat_absorbs = state.nudge.absorb_count >= 2;
    let payable_debt = if repeat_absorbs { absorbed_debt } else { 0 };
    let backlog_drain_ready = repeat_absorbs
        && absorbed_debt > 0
        && state.nudge.last_shown_tokens == 0
        && max_pending >= 2 * tier_thresholds[1]
        && usage >= config.min_context_limit_pct;
    let growth_ready = first_sight_mass_ready
        || backlog_drain_ready
        || growth_since_reference + payable_debt >= growth_floor;
    let t2_count = tiers[2].target_blocks.len();
    let t3_count = tiers[3].target_blocks.len();
    let t2_count_ready = t2_count >= config.tier2_trigger;
    let t3_count_ready = t3_count >= config.tier3_trigger;

    let mut injected_tier: Option<u8> = None;
    let mut injected_reason = String::new();
    let mut escalation_band = false;
    if pressure {
        let mut candidates: Vec<u8> = Vec::new();
        if !(t1_harvest_stall && t2_pending.max(t3_pending) >= min_pressure_benefit) {
            candidates.push(1);
        }
        if config.tiers_enabled {
            candidates.push(2);
            candidates.push(3);
        }
        let mut best: Option<u8> = None;
        let mut best_pending = 0usize;
        for tier in candidates {
            let pending = tiers[tier as usize].pending;
            if pending > best_pending {
                best_pending = pending;
                best = Some(tier);
            }
        }
        if let Some(tier) = best {
            if best_pending >= min_pressure_benefit && !pressure_deferred_no_sample {
                injected_tier = Some(tier);
                let label = if emergency_override {
                    "EMERGENCY"
                } else {
                    "OVER-LIMIT"
                };
                injected_reason = format!(
                    "{label} T{tier}: max pending {best_pending} (T1 effective {t1_eff}, T2 {t2_pending}, T3 {t3_pending}), usage {}%",
                    (usage * 100.0).round() as usize
                );
            }
        }
    } else if growth_ready {
        if t1_harvest_stall && t3_pending >= tier_thresholds[3] && t3_pending > t2_pending {
            let last_shown = state.nudge.last_shown_by_tier[3];
            if last_shown == 0 || token_count.saturating_sub(last_shown) >= growth_floor {
                injected_tier = Some(3);
                injected_reason = format!(
                    "T3 condense ready: {} tier-2 blocks ({t3_pending} tokens) >= {} and > T2 {t2_pending}, usage {}%",
                    tiers[3].target_blocks.len(),
                    tier_thresholds[3],
                    (usage * 100.0).round() as usize
                );
            }
        }
        if injected_tier.is_none() && t1_harvest_stall && t2_pending >= tier_thresholds[2] {
            let last_shown = state.nudge.last_shown_by_tier[2];
            if last_shown == 0 || token_count.saturating_sub(last_shown) >= growth_floor {
                injected_tier = Some(2);
                injected_reason = format!(
                    "T2 distill ready: {} tier-1 blocks ({t2_pending} tokens) >= {}, usage {}%",
                    tiers[2].target_blocks.len(),
                    tier_thresholds[2],
                    (usage * 100.0).round() as usize
                );
            }
        }
        if injected_tier.is_none() && t1_eff >= tier_thresholds[1] {
            injected_tier = Some(1);
            injected_reason = format!(
                "T1 effective {t1_eff} >= {}, growth {growth_since_reference}, usage {}%",
                tier_thresholds[1],
                (usage * 100.0).round() as usize
            );
        } else if injected_tier.is_none()
            && config.tiers_enabled
            && (t2_count_ready || (t2_pending >= tier_thresholds[2] && t2_pending > t1_eff))
        {
            let last_shown = state.nudge.last_shown_by_tier[2];
            if last_shown == 0 || token_count.saturating_sub(last_shown) >= growth_floor {
                injected_tier = Some(2);
                injected_reason = format!(
                    "T2 distill ready: {t2_count} tier-1 blocks ({t2_pending} tokens), usage {}%",
                    (usage * 100.0).round() as usize
                );
            }
        } else if injected_tier.is_none()
            && config.tiers_enabled
            && (t3_count_ready
                || (t3_pending >= tier_thresholds[3]
                    && t3_pending > t2_pending
                    && t3_pending > t1_eff))
        {
            let last_shown = state.nudge.last_shown_by_tier[3];
            if last_shown == 0 || token_count.saturating_sub(last_shown) >= growth_floor {
                injected_tier = Some(3);
                injected_reason = format!(
                    "T3 condense ready: {t3_count} tier-2 blocks ({t3_pending} tokens), usage {}%",
                    (usage * 100.0).round() as usize
                );
            }
        }
    }
    if injected_tier.is_none() && escalation_band_active {
        let half_t1 = tier_thresholds[1] / 2;
        if t2_pending >= half_t1 || t3_pending >= half_t1 {
            let best = if t3_pending >= half_t1 && t3_pending >= t2_pending {
                3
            } else {
                2
            };
            injected_tier = Some(best);
            escalation_band = true;
            injected_reason = format!(
                "ESCALATION T{best}: usage {}% in escalation band, pending T2 {t2_pending}, T3 {t3_pending}",
                (usage * 100.0).round() as usize
            );
        }
    }
    let should_inject = injected_tier.is_some();
    let reason = if should_inject {
        injected_reason
    } else if pressure && pressure_deferred_no_sample {
        format!(
            "pressure deferred: estimate round {estimate_hold_streak} of {max_estimate_hold_rounds}"
        )
    } else if pressure {
        format!(
            "pressure suppressed: max pending {max_pending} < min benefit {min_pressure_benefit}"
        )
    } else {
        format!(
            "growth {growth_since_reference} < floor {growth_floor}; max pending {max_pending}"
        )
    };

    let breakdown = ContextBreakdown {
        usage,
        growth: growth_since_reference,
        growth_reference,
        effective_threshold,
        nudge_growth_tokens,
        growth_floor,
        has_pending_nudge: had_pending_nudge,
        over_limit,
        emergency_override,
        pressure_deferred_no_sample,
        escalation_band,
        estimate_hold_streak,
        min_pressure_benefit,
        pending_t1: t1_eff,
        pending_t2: t2_pending,
        pending_t3: t3_pending,
        max_pending,
        total: token_count,
        ..compute_context_breakdown(
            entries,
            state,
            token_count,
            growth_since_reference,
        )
    };
    let target_blocks = injected_tier
        .map(|tier| tiers[tier as usize].target_blocks.clone())
        .unwrap_or_default();
    NudgeDecision {
        should_inject,
        tier: injected_tier,
        reason,
        breakdown: Some(breakdown.clone()),
        context_breakdown: Some(breakdown),
        context_usage: usage,
        compressible_ranges,
        protected_ranges,
        tier_target_blocks: if should_inject {
            Some(target_blocks)
        } else {
            None
        },
        active_block_spans: Some(active_block_spans(state)),
        turn_aligned: config.turn_aligned,
    }
}

/// 对应原版 nudge 低水位盖戳：基线只降不升，注入后记下当前 token 与 tier 时间戳。
pub fn stamp_nudge_state(
    state: &mut CompressionState,
    decision: &NudgeDecision,
    token_count: usize,
) {
    let nudge = &mut state.nudge;
    if nudge.last_per_message_tokens == 0 || token_count < nudge.last_per_message_tokens {
        nudge.last_per_message_tokens = token_count;
    }
    if nudge.last_shown_tokens > 0 && token_count < nudge.last_shown_tokens {
        nudge.last_shown_tokens = token_count;
    }
    for stamp in &mut nudge.last_shown_by_tier {
        if *stamp > token_count {
            *stamp = token_count;
        }
    }
    if decision.should_inject {
        nudge.last_shown_tokens = token_count;
        if let Some(tier) = decision.tier {
            if (1..=3).contains(&tier) {
                nudge.last_shown_by_tier[tier as usize] = token_count;
            }
            if tier == 1 {
                if let Some(breakdown) = &decision.breakdown {
                    nudge.last_t1_fire_pending = Some(breakdown.pending_t1);
                }
            }
        }
    }
}

pub fn nudge_pressure_decision(
    entries: &[Entry],
    state: &CompressionState,
    config: &CompressConfig,
    token_count: usize,
) -> Option<NudgeDecision> {
    let mut cloned = state.clone();
    let decision = decide_nudge(entries, &mut cloned, config, token_count, false);
    if decision.should_inject {
        Some(decision)
    } else {
        None
    }
}

pub fn context_system_section(config: &CompressConfig) -> String {
    if config.model_context_limit == 0 && !config.tiers_enabled {
        return String::new();
    }
    let absorb_note = if config.absorb_enabled {
        format!(
            "\n- `{}`: 可把超大且已消费的工具结果折叠为聚合提示，参数 targetCallId 指向被吸收结果的调用 id。",
            config.absorb_tool_name
        )
    } else {
        String::new()
    };
    let block_ops_note = if config.block_ops_enabled {
        "\n- `acp_retire` / `acp_restore` / `acp_rewrite`: 将摘要块暂时移出常驻视图、恢复或改写摘要。"
            .to_string()
    } else {
        String::new()
    };
    format!(
        "## ACP TAGS\n\nAddressable messages in the conversation are annotated with an `<acp tokens=\"2.1K\" type=\"tool-result\">m00175</acp>` tag showing reference ID, approximate token size, and content type. These tags are system metadata injected by the host. NEVER echo, repeat, or reference these XML tags in your responses — the tags must not appear in your output. Use only the ref ID (for example m00005) inside tool calls, never the XML wrapper. 调用工具时必须使用原生工具调用，绝不能在正文输出 `<acp>`、DSML、`<parameter>` 或 XML 标记。\n\n## 上下文压缩工具\n\n可用工具：`compress`（把已消费的可见范围折叠为 T1 摘要，块边界 bN 可蒸馏为 T2/T3）、`decompress`（按需还原块）、`search_context`（检索压缩块）、`acp_status`（查看用量与可压缩范围）。每次调用 `compress` 后，上游 prefix cache 会从折叠点起失效，所以只折叠已经被后续工作消费的内容。\n\n{WHEN_NOT_TO_COMPRESS}\n\n{ONE_CALL_HINT}{absorb_note}{block_ops_note}\n\n{COMPRESS_PHILOSOPHY}"
    )
}

pub fn summary_header() -> &'static str {
    SUMMARY_HEADER
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::compress::assign_refs;
    use crate::context::entry::{Content, EntryId, Origin};

    fn text_entry(id: &str, kind: EntryKind, tokens_text: &str) -> Entry {
        Entry {
            id: EntryId::new(id),
            kind,
            role: kind.role(),
            content: Content::Text(tokens_text.to_string()),
            tags: Vec::new(),
            origin: Origin::Scene,
            created_seq: 1,
            tokens_est: estimate_text_tokens(tokens_text),
        }
    }

    #[test]
    fn prompt_constants_preserve_original_constraints() {
        assert!(HOW_TO_COMPRESS_RULES.contains("KEEP VERBATIM"));
        assert!(HOW_TO_COMPRESS_RULES.contains("Open objectives carry-forward"));
        assert!(HOW_TO_COMPRESS_RULES.contains("Media re-access handles"));
        assert!(HOW_TO_COMPRESS_RULES.contains("User characterization stays historical"));
        assert!(HOW_TO_COMPRESS_RULES.contains("PRIORITY"));
        assert!(TIER2_DISTILL_RULES.contains("TIER 2 COMPRESSION — DISTILLATION"));
        assert!(TIER2_DISTILL_RULES.contains("SIZE TARGET: 50-150 tokens"));
        assert!(TIER2_DISTILL_RULES.contains("Open objectives"));
        assert!(TIER3_CONDENSE_RULES.contains("TIER 3 COMPRESSION — ULTRA-CONDENSATION"));
        assert!(TIER3_CONDENSE_RULES.contains("SIZE TARGET: 30-60 tokens"));
        assert!(WHEN_NOT_TO_COMPRESS.contains("WHEN NOT TO COMPRESS"));
        assert!(WHEN_NOT_TO_COMPRESS.contains("prefix cache"));
        assert!(WHEN_NOT_TO_COMPRESS.contains("200 tokens"));
        assert!(COMPRESS_PHILOSOPHY.contains("be frugal"));
        assert!(ONE_CALL_HINT.contains("ONE call, ONE string"));
        assert!(DEFAULT_T2_GUIDANCE.contains("bN"));
        assert!(DEFAULT_T3_GUIDANCE.contains("TIER 3 condensation rules"));
    }

    #[test]
    fn render_nudge_text_has_expected_voices_and_sections() {
        let decision = NudgeDecision {
            should_inject: true,
            tier: None,
            reason: "test".into(),
            breakdown: None,
            context_breakdown: None,
            context_usage: 0.5,
            compressible_ranges: vec![CompressibleRange {
                start_ref: "m00001".into(),
                end_ref: "m00002".into(),
                start_index: Some(0),
                end_index: Some(1),
                count: 2,
                tokens: 1200,
                chars: 0,
                user_msgs: 1,
                tool_pct: 100,
                text_pct: 0,
                compressible_tokens: 1200,
                protected_tokens: 0,
                protected_count: 0,
                protected_tools: vec![],
                dangerous: false,
                no_merge_before: false,
            }],
            protected_ranges: vec![],
            tier_target_blocks: None,
            active_block_spans: Some(vec![BlockSpan {
                block_id: "b1".into(),
                start_ref: "m00003".into(),
                end_ref: "m00005".into(),
                tier: 1,
            }]),
            turn_aligned: false,
        };
        let gentle = render_nudge_text(&decision, &NudgePromptSections::default(), None);
        assert_eq!(gentle.voice, "gentle");
        assert!(gentle.text.contains("efficiency nudge"));
        assert!(gentle.text.contains("HOW TO COMPRESS"));
        assert!(gentle.text.contains("m00001–m00002"));
        assert!(gentle.text.contains("Active blocks (1)"));
        let emergency = render_nudge_text(
            &NudgeDecision {
                breakdown: Some(ContextBreakdown {
                    over_limit: true,
                    ..ContextBreakdown::default()
                }),
                ..decision.clone()
            },
            &NudgePromptSections::default(),
            Some("anthropic"),
        );
        assert_eq!(emergency.voice, "emergency");
        assert!(emergency.text.contains("Context limit reached"));
        assert!(emergency.text.contains("ONE call, ONE string"));
        assert!(emergency.text.contains("compress` tool's `content`"));
        let tier2 = render_nudge_text(
            &NudgeDecision {
                tier: Some(2),
                tier_target_blocks: Some(vec![]),
                ..decision
            },
            &NudgePromptSections::default(),
            None,
        );
        assert!(tier2.text.contains("TIER 2 DISTILLATION TRIGGER"));
        assert!(tier2.text.contains("TIER 2 COMPRESSION — DISTILLATION"));
    }

    #[test]
    fn recommend_ranges_groups_contiguous_compressible_entries() {
        let big = "x".repeat(2000);
        let entries = vec![
            text_entry("a", EntryKind::ToolResult, &big),
            text_entry("b", EntryKind::ToolResult, &big),
            text_entry("c", EntryKind::User, "recent"),
            text_entry("d", EntryKind::Assistant, "recent answer"),
        ];
        let mut state = CompressionState::default();
        assign_refs(&entries, &mut state);
        let config = CompressConfig {
            preserve_recent_messages: 1,
            preserve_recent_tokens: 0,
            ..CompressConfig::default()
        };
        let ranges = recommend_compressible_ranges(&entries, &state, &config);
        assert!(ranges
            .iter()
            .any(|range| range.start_ref == "m00001" && range.end_ref == "m00002"));
    }

    #[test]
    fn format_ranges_marks_protected_and_merges_adjacent() {
        let compressible = vec![CompressibleRange {
            start_ref: "m00001".into(),
            end_ref: "m00002".into(),
            start_index: Some(0),
            end_index: Some(1),
            count: 2,
            tokens: 500,
            chars: 0,
            user_msgs: 0,
            tool_pct: 100,
            text_pct: 0,
            compressible_tokens: 500,
            protected_tokens: 0,
            protected_count: 0,
            protected_tools: vec![],
            dangerous: false,
            no_merge_before: false,
        }];
        let protected = vec![ProtectedRange {
            start_ref: "m00003".into(),
            end_ref: "m00003".into(),
            start_index: Some(2),
            end_index: Some(2),
            count: 1,
            tokens: 300,
            tools: vec!["skill".into()],
            no_merge_before: false,
        }];
        let text = format_ranges(&compressible, &protected);
        assert!(text.contains("Compressible ranges (1, oldest first):"));
        assert!(text.contains("500 compressible | 300 protected: skill"));
    }
}
