import { useMemo } from "react";
import type { KnowledgeDocument } from "../../api";
import type { ResearchSessionView } from "./types";
import {
  extractFindings,
  extractTodos,
  firstSentence,
  sessionDigest,
  toolCallCount,
} from "./derive";

interface Props {
  session: ResearchSessionView;
  docs: KnowledgeDocument[];
  docsLoading: boolean;
  docsError: string | null;
  onOpenDoc: (docId: string) => void;
}

const KIND_LABEL: Record<string, string> = {
  fulltext: "全文",
  pool_summary: "池摘要",
  local_import: "本地导入",
};

const PUBLIC_TOOLS: Array<[string, string]> = [
  ["search_literature", "外部检索，只回题录/摘要"],
  ["expand_literature", "沿引文网络扩展候选文献"],
  ["screen_literature", "逐条筛选并留痕纳入/排除理由"],
  ["fetch_fulltext", "拉开放原文 → 切块向量化入知识库"],
  ["read_paper", "按章节/段落精读已取回全文"],
  ["search_fulltext", "已取回全文的语义检索"],
  ["search_knowledge", "本地知识库混合检索（池摘要/导入/全文）"],
];

function clip(text: string, max: number): string {
  const s = text.replace(/\s+/g, " ").trim();
  return s.length > max ? `${s.slice(0, max)}…` : s;
}

function kindLabel(kind: string): string {
  return KIND_LABEL[kind] ?? kind;
}

function evidenceMeta(doc: KnowledgeDocument): string {
  const parts: string[] = [];
  if (doc.authors) parts.push(clip(doc.authors, 28));
  if (doc.year) parts.push(String(doc.year));
  if (doc.venue) parts.push(clip(doc.venue, 22));
  else if (doc.source) parts.push(doc.source);
  return parts.join(" · ") || doc.id;
}

export default function ResearchInsightPanel({
  session,
  docs,
  docsLoading,
  docsError,
  onOpenDoc,
}: Props) {
  const findings = useMemo(() => extractFindings(session), [session]);
  const todos = useMemo(() => extractTodos(session), [session]);
  const evidenceDocs = useMemo(() => {
    const list = docs.filter((doc) => doc.kind === "fulltext" || doc.kind === "pool_summary");
    return [...list].sort((a, b) => {
      if (a.kind === b.kind) return 0;
      return a.kind === "fulltext" ? -1 : 1;
    });
  }, [docs]);
  const fulltextCount = evidenceDocs.filter((doc) => doc.kind === "fulltext").length;
  const poolCount = evidenceDocs.filter((doc) => doc.kind === "pool_summary").length;
  const calls = toolCallCount(session);
  const title =
    session.title ||
    (session.need ? firstSentence(session.need) : "") ||
    "当前会话";
  const statusLabel = session.running
    ? "运行中"
    : session.error
      ? "出错"
      : session.summaryData
        ? "已收工"
        : session.turns.length > 0
          ? "等待继续"
          : "空闲";

  return (
    <div className="insight-pane">
      <div className="insight-hero">
        <div className="eyebrow">Research Insight · 当前会话</div>
        <h2>{title}</h2>
        <p>{sessionDigest(session)}</p>
        <div className="insight-rq">
          <span>研究问题：{session.need ? clip(session.need, 34) : "未填写"}</span>
          <span>
            证据：{fulltextCount} 篇全文 / {poolCount} 篇池摘要
          </span>
          <span>状态：{statusLabel}</span>
          {todos[0] && <span>下一步：{clip(todos[0].text, 24)}</span>}
        </div>
        <div className="insight-prog">
          <div className="ip">
            <b>{session.turns.length}</b>
            <span>模型轮次</span>
          </div>
          <div className="ip">
            <b>{calls}</b>
            <span>工具调用</span>
          </div>
          <div className="ip">
            <b>{fulltextCount}</b>
            <span>精读全文</span>
          </div>
        </div>
      </div>

      <div className="rp-card findings-card">
        <div className="rp-card-head">
          <h3>关键发现</h3>
          <span className="rp-sub">来自当前会话助手回复 / 工具回执</span>
        </div>
        {findings.length === 0 ? (
          <div className="rp-empty">
            当前会话尚无可提取的结论 / 对比 / 缺口语句；助手回复与工具回执产生后这里会按关键词实时归类。
          </div>
        ) : (
          findings.map((item) => (
            <div className="finding" key={`${item.kind}-${item.round}-${item.title}`}>
              <div className="fh">
                <span className="tagp">{item.kind}</span>
                <span style={{ marginLeft: "auto" }}>第 {item.round} 轮</span>
              </div>
              <b>{item.title}</b>
              {item.body && <p>{item.body}</p>}
              <div className="ev">
                来源：{item.source} · 第 {item.round} 轮
              </div>
            </div>
          ))
        )}
      </div>

      <div className="rp-card evidence-card">
        <div className="rp-card-head">
          <h3>证据链与精读文献</h3>
          <span className="rp-sub">点击定位到右侧知识库文档</span>
        </div>
        {docsLoading ? (
          <div className="rp-empty">加载知识库文献…</div>
        ) : docsError ? (
          <div className="rp-empty rp-danger">{docsError}</div>
        ) : evidenceDocs.length === 0 ? (
          <div className="rp-empty">知识库尚无全文或池摘要文献；到右列同步科研库或导入文献后会在这里出现。</div>
        ) : (
          <div className="evidence-list">
            {evidenceDocs.map((doc) => (
              <button
                type="button"
                className="evidence-row"
                key={doc.id}
                onClick={() => onOpenDoc(doc.id)}
                title={doc.title}
              >
                <span className={`kb-kind kb-kind-${doc.kind}`}>{kindLabel(doc.kind)}</span>
                <span className="t">{doc.title}</span>
                <span className="m">{evidenceMeta(doc)}</span>
              </button>
            ))}
          </div>
        )}
      </div>

      <div className="rp-card">
        <div className="rp-card-head">
          <h3>待办与下一步</h3>
        </div>
        {todos.length === 0 ? (
          <div className="rp-empty">当前会话没有明确的待办/下一步语句；产生后从助手回复与行动说明中提取。</div>
        ) : (
          todos.map((todo, index) => (
            <div className="todo-row" key={`${todo.round}-${todo.text}`}>
              <span className="todo-num">{index + 1}</span>
              <span>
                {todo.text}
                <span className="todo-round"> · 第 {todo.round} 轮</span>
              </span>
            </div>
          ))
        )}
      </div>

      <div className="rp-card">
        <div className="rp-card-head">
          <h3>公开工具能力</h3>
          <span className="rp-sub">科研助手已注册工具</span>
        </div>
        {PUBLIC_TOOLS.map(([name, desc]) => (
          <div className="tool-row" key={name}>
            <code>{name}</code>
            <span>{desc}</span>
          </div>
        ))}
      </div>
    </div>
  );
}
