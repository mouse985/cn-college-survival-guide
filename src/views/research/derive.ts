import type { ResearchSessionView, ResearchTraceItemView } from "./types";

export interface ExtractedFinding {
  kind: "结论" | "对比" | "缺口";
  title: string;
  body: string;
  round: number;
  source: string;
}

export interface ExtractedTodo {
  text: string;
  round: number;
}

export interface TraceWithRound extends ResearchTraceItemView {
  round: number;
}

export function allTrace(session: ResearchSessionView): TraceWithRound[] {
  const out: TraceWithRound[] = [];
  for (const turn of session.turns) {
    for (const item of turn.trace) out.push({ ...item, round: turn.round });
  }
  return out;
}

export function toolCallCount(session: ResearchSessionView): number {
  return allTrace(session).length;
}

const RETRIEVAL_RE = /(search|fetch|read_paper|cite_fetch|expand_literature)/i;

export function retrievalCount(session: ResearchSessionView): number {
  return allTrace(session).filter((item) => RETRIEVAL_RE.test(item.name)).length;
}

export function messageCount(session: ResearchSessionView): number {
  const assistant = session.turns.filter(
    (turn) => turn.text.trim().length > 0 || turn.notes.length > 0 || turn.trace.length > 0,
  ).length;
  return (session.need ? 1 : 0) + assistant;
}

export function latestTrace(session: ResearchSessionView): TraceWithRound | null {
  const list = allTrace(session);
  return list.length > 0 ? list[list.length - 1] : null;
}

export function latestAssistantText(session: ResearchSessionView): string | null {
  for (let i = session.turns.length - 1; i >= 0; i -= 1) {
    const turn = session.turns[i];
    const text = turn.text.trim();
    if (text) return text;
    const notes = turn.notes.join("\n").trim();
    if (notes) return notes;
  }
  return null;
}

export function latestErrorText(session: ResearchSessionView): string | null {
  return session.error || null;
}

export function firstSentence(text: string): string {
  const clean = text
    .replace(/[#>*_`]/g, "")
    .replace(/\s+/g, " ")
    .trim();
  if (!clean) return "";
  const match = clean.match(/^(.{1,140}?)(?:[。！？!?]|\.(?=\s|$)|$)/);
  const sentence = (match?.[1] ?? clean).trim();
  return sentence.length > 120 ? `${sentence.slice(0, 120)}…` : sentence;
}

function clip(text: string, max: number): string {
  const clean = text.replace(/\s+/g, " ").trim();
  return clean.length > max ? `${clean.slice(0, max)}…` : clean;
}

function splitSentences(text: string): string[] {
  return text
    .replace(/\s+/g, " ")
    .split(/(?<=[。！？!?；;])/)
    .map((part) => part.replace(/^[\s\-*•\d.、)）]+/, "").trim())
    .filter(Boolean);
}

const GAP_RE = /(缺口|不足|尚未|未解决|缺少|缺乏|局限|空白|有待|未来工作|后续工作)/;
const COMPARE_RE = /(对比|相比|相较|权衡|优于|不如|取舍|差异|vs\.?|versus|而.{0,12}更)/i;
const CONCLUSION_RE = /(结论|表明|证明|显示|发现|因此|可见|归因|说明|支持.{0,8}观点)/;

function classify(text: string): ExtractedFinding["kind"] | null {
  if (GAP_RE.test(text)) return "缺口";
  if (COMPARE_RE.test(text)) return "对比";
  if (CONCLUSION_RE.test(text)) return "结论";
  return null;
}

export function extractFindings(session: ResearchSessionView): ExtractedFinding[] {
  const picked: Record<ExtractedFinding["kind"], ExtractedFinding | null> = {
    结论: null,
    对比: null,
    缺口: null,
  };
  const seen = new Set<string>();
  const visit = (text: string, round: number, source: string) => {
    for (const sentence of splitSentences(text)) {
      if (seen.has(sentence)) continue;
      seen.add(sentence);
      const kind = classify(sentence);
      if (!kind || picked[kind]) continue;
      const sentences = splitSentences(sentence);
      const title = clip(sentences[0] ?? sentence, 110);
      const body = clip(sentences.slice(1).join(" "), 160);
      if (title.length < 6) continue;
      picked[kind] = { kind, title, body, round, source };
    }
  };
  for (const turn of session.turns) {
    for (const note of turn.notes) {
      visit(note, turn.round, "模型行动说明");
    }
    if (turn.text.trim()) {
      for (const line of turn.text.split(/\n+/)) {
        if (line.trim()) visit(line, turn.round, "模型回复");
      }
    }
    for (const item of turn.trace) {
      if (!item.running && item.brief) visit(item.brief, turn.round, `工具回执 ${item.name}`);
    }
  }
  return (["结论", "对比", "缺口"] as const)
    .map((kind) => picked[kind])
    .filter((item): item is ExtractedFinding => item !== null);
}

const NEXT_RE = /(下一步|待办|接下来|后续|TODO)/i;

export function extractTodos(session: ResearchSessionView): ExtractedTodo[] {
  const out: ExtractedTodo[] = [];
  const seen = new Set<string>();
  const push = (text: string, round: number) => {
    const clean = text.replace(/^[\s\-*•\d.、)）]+/, "").replace(/^\[ \]\s*/, "").trim();
    if (clean.length < 4 || seen.has(clean)) return;
    seen.add(clean);
    out.push({ text: clip(clean, 140), round });
  };
  for (const turn of session.turns) {
    const chunks = [...turn.notes, ...turn.text.split(/\n+/)];
    for (const raw of chunks) {
      const line = raw.trim();
      if (!line) continue;
      if (/^\s*[-*]\s*\[ \]/.test(line)) {
        push(line.replace(/^\s*[-*]\s*\[ \]\s*/, ""), turn.round);
        continue;
      }
      if (NEXT_RE.test(line)) {
        for (const sentence of splitSentences(line)) {
          if (NEXT_RE.test(sentence)) push(sentence.replace(/^.*?(下一步|待办|接下来|后续|TODO)\s*[:：]?/i, ""), turn.round);
        }
      }
    }
  }
  return out.slice(0, 5);
}

export function sessionDigest(session: ResearchSessionView): string {
  const data = session.summaryData;
  if (data) {
    const sourceParts = Object.entries(data.stats.by_source)
      .map(([key, value]) => `${key} ${value}`)
      .join(" / ");
    const parts = [`覆盖 ${data.stats.total} 篇 · ${data.rounds} 轮`];
    if (sourceParts) parts.push(`来源：${sourceParts}`);
    if (data.stopped_reason) parts.push(`已停止：${data.stopped_reason}`);
    return parts.join("；");
  }
  if (session.error) return `会话出现错误：${session.error}`;
  if (session.need) {
    const state = session.running ? "运行中" : session.turns.length > 0 ? "等待继续" : "尚未开始";
    return `研究需求：${clip(session.need, 160)}；当前${state}，已完成 ${session.turns.length} 轮、${toolCallCount(session)} 次工具调用。`;
  }
  return session.turns.length > 0
    ? `当前会话已完成 ${session.turns.length} 轮、${toolCallCount(session)} 次工具调用。`
    : "当前会话还没有研究需求或回复。";
}

export function summarizeContextInsightsPayload(data: unknown): string {
  if (Array.isArray(data)) return `${data.length} 条步骤快照`;
  if (data && typeof data === "object") {
    const record = data as Record<string, unknown>;
    const parts: string[] = [];
    const steps = record.steps;
    if (Array.isArray(steps)) parts.push(`${steps.length} 步`);
    else if (typeof steps === "number") parts.push(`${steps} 步`);
    for (const key of ["rounds", "messages", "toolCalls", "cacheHitRate", "cacheHit"]) {
      const value = record[key];
      if (typeof value === "number") parts.push(`${key} ${value}`);
    }
    const tokens = record.totalTokens ?? record.tokens ?? record.estimatedTokens;
    if (typeof tokens === "number") parts.push(`tokens ${tokens}`);
    if (parts.length > 0) return parts.join(" · ");
    return `已返回 ${Object.keys(record).length} 个字段`;
  }
  if (typeof data === "number" || typeof data === "string") return String(data);
  return "已返回上下文数据";
}
