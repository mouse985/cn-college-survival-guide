import { useEffect, useMemo, useRef, useState } from "react";
import {
  clientDiag,
  contextInsightsSession,
  knowledgeDocuments,
  knowledgeGraph,
  knowledgeStatus,
} from "../../api";
import type {
  KnowledgeDocument,
  KnowledgeGraphView,
  KnowledgeStatus,
} from "../../api";
import type { ResearchNavigateOptions, ResearchSessionView, ResearchViewKey } from "./types";
import {
  extractFindings,
  firstSentence,
  latestAssistantText,
  latestErrorText,
  latestTrace,
  messageCount,
  retrievalCount,
  summarizeContextInsightsPayload,
  toolCallCount,
} from "./derive";
import { ensureAutoVectorIndex, ensureKnowledgeAutoSync } from "./knowledgeIndex";

interface Props {
  session: ResearchSessionView;
  onNavigate: (view: ResearchViewKey, opts?: ResearchNavigateOptions) => void;
}

const KIND_LABEL: Record<string, string> = {
  fulltext: "全文",
  pool_summary: "池摘要",
  local_import: "本地导入",
};

const NODE_TYPE_LABEL: Record<string, string> = {
  paper: "文献",
  concept: "概念",
  method: "方法",
  author: "作者",
  venue: "期刊",
};

function kindLabel(kind: string): string {
  return KIND_LABEL[kind] ?? kind;
}

function clip(text: string, max: number): string {
  const s = text.replace(/\s+/g, " ").trim();
  return s.length > max ? `${s.slice(0, max)}…` : s;
}

function fmtTokens(value: number): string {
  if (value >= 1_000_000) {
    const m = value / 1_000_000;
    return `${Number.isInteger(m) ? m : m.toFixed(2)}M`;
  }
  if (value >= 1000) {
    const k = value / 1000;
    return `${k >= 100 ? Math.round(k) : k.toFixed(1)}k`;
  }
  return String(value);
}

export default function ResearchPanelBrief({ session, onNavigate }: Props) {
  const [status, setStatus] = useState<KnowledgeStatus | null>(null);
  const [docs, setDocs] = useState<KnowledgeDocument[]>([]);
  const [graph, setGraph] = useState<KnowledgeGraphView | null>(null);
  const [kbError, setKbError] = useState<string | null>(null);
  const [graphError, setGraphError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [insightsData, setInsightsData] = useState<unknown>(null);
  const [insightsError, setInsightsError] = useState<string | null>(null);
  const [tick, setTick] = useState(0);
  const [indexing, setIndexing] = useState(false);
  const [indexError, setIndexError] = useState<string | null>(null);
  const sessionKeyRef = useRef<string | null | undefined>(undefined);
  const statusSessionRef = useRef<string | null>(null);
  const autoIndexKeyRef = useRef("");

  useEffect(() => {
    if (!session.running) return;
    const timer = window.setInterval(() => setTick((n) => n + 1), 5000);
    return () => window.clearInterval(timer);
  }, [session.running]);

  useEffect(() => {
    let cancelled = false;
    const sessionId = session.sessionId;
    if (!sessionId) {
      setStatus(null);
      setDocs([]);
      setGraph(null);
      setKbError(null);
      setGraphError(null);
      setLoading(false);
      return;
    }
    if (sessionKeyRef.current !== sessionId) {
      sessionKeyRef.current = sessionId;
      setStatus(null);
      setDocs([]);
      setGraph(null);
      setKbError(null);
      setGraphError(null);
      setIndexing(false);
      setIndexError(null);
      autoIndexKeyRef.current = "";
      statusSessionRef.current = null;
    }
    setLoading(true);
    setKbError(null);
    setGraphError(null);
    void (async () => {
      let syncError: string | null = null;
      try {
        await ensureKnowledgeAutoSync(sessionId, session.running ? "brief-poll" : "brief");
      } catch (err) {
        syncError = `自动同步知识库失败：${String(err)}`;
        clientDiag("panel", `sync session=${sessionId} err=${String(err)}`);
      }
      if (cancelled) return;
      const [statusRes, docsRes, graphRes] = await Promise.allSettled([
        knowledgeStatus(sessionId),
        knowledgeDocuments(undefined, sessionId),
        knowledgeGraph({ limit: 48, sessionId }),
      ]);
      if (cancelled) return;
      let kbErr = syncError;
      if (statusRes.status === "fulfilled") {
        statusSessionRef.current = sessionId;
        setStatus(statusRes.value);
      } else {
        setStatus(null);
        kbErr = `读取知识库状态失败：${String(statusRes.reason)}`;
        clientDiag("panel", `status session=${sessionId} err=${String(statusRes.reason)}`);
      }
      if (docsRes.status === "fulfilled") {
        setDocs(docsRes.value);
      } else {
        setDocs([]);
        kbErr = kbErr ?? `读取知识库文档失败：${String(docsRes.reason)}`;
        clientDiag("panel", `documents session=${sessionId} err=${String(docsRes.reason)}`);
      }
      if (graphRes.status === "fulfilled") {
        setGraph(graphRes.value);
        setGraphError(null);
      } else {
        setGraph(null);
        setGraphError(`读取知识图谱失败：${String(graphRes.reason)}`);
        clientDiag("panel", `graph session=${sessionId} err=${String(graphRes.reason)}`);
      }
      setKbError(kbErr);
      setLoading(false);
    })();
    return () => {
      cancelled = true;
    };
  }, [tick, session.sessionId, session.turns.length, session.running]);

  useEffect(() => {
    if (!session.sessionId) {
      setInsightsData(null);
      setInsightsError(null);
      return;
    }
    let cancelled = false;
    setInsightsError(null);
    setInsightsData(null);
    void contextInsightsSession(session.sessionId)
      .then((value) => {
        if (cancelled) return;
        setInsightsData(value);
      })
      .catch((err) => {
        if (cancelled) return;
        setInsightsData(null);
        setInsightsError(String(err));
        clientDiag("panel", `insights session=${session.sessionId} err=${String(err)}`);
      });
    return () => {
      cancelled = true;
    };
  }, [tick, session.sessionId, session.turns.length, session.running]);

  useEffect(() => {
    const sid = session.sessionId;
    if (!sid || statusSessionRef.current !== sid) return;
    if (!status) return;
    const modelMismatch = !!(
      status.configuredEmbedModel &&
      status.embedModel &&
      status.configuredEmbedModel !== status.embedModel
    );
    const needsIndex = !status.vectorsReady || status.pendingVectors > 0 || modelMismatch;
    if (!needsIndex) return;
    if (status.chunks === 0 && !modelMismatch && status.pendingVectors === 0) return;
    const key = `${sid}:${status.chunks}:${status.vectorChunks}:${status.pendingVectors}:${status.embedModel ?? ""}:${status.configuredEmbedModel ?? ""}`;
    if (autoIndexKeyRef.current === key) return;
    autoIndexKeyRef.current = key;
    let cancelled = false;
    setIndexing(true);
    setIndexError(null);
    void ensureAutoVectorIndex(sid, `brief:${sid}`)
      .then(() => {
        if (cancelled) return;
        setIndexing(false);
        setTick((n) => n + 1);
      })
      .catch((err) => {
        if (cancelled) return;
        setIndexing(false);
        setIndexError(`向量索引自动建立失败：${String(err)}`);
      });
    return () => {
      cancelled = true;
    };
  }, [status, session.sessionId]);

  const calls = toolCallCount(session);
  const retrievals = retrievalCount(session);
  const messages = messageCount(session);
  const lastTrace = latestTrace(session);
  const lastAssistant = latestAssistantText(session);
  const lastError = latestErrorText(session);
  const findings = useMemo(() => extractFindings(session), [session]);
  const fulltextCount = docs.filter((doc) => doc.kind === "fulltext").length;

  const graphTypes = useMemo(() => {
    const counts = new Map<string, number>();
    for (const node of graph?.nodes ?? []) {
      counts.set(node.nodeType, (counts.get(node.nodeType) ?? 0) + 1);
    }
    return [...counts.entries()].sort((a, b) => b[1] - a[1]);
  }, [graph]);

  const recentDocs = useMemo(() => docs.slice(0, 3), [docs]);
  const ctxBudget = session.ctx?.budget_tokens || 24000;
  const ctxPct =
    session.ctx && session.ctx.tokens_est > 0
      ? Math.min(100, Math.round((session.ctx.tokens_est / ctxBudget) * 100))
      : null;

  const openResearchInsight = () => onNavigate("research", { researchTarget: "insight" });
  const openResearchKnowledge = () => onNavigate("research", { researchTarget: "knowledge" });

  return (
    <div className="rp-brief">
      <div
        className="rp-mod"
        role="button"
        tabIndex={0}
        onClick={() => onNavigate("context")}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            onNavigate("context");
          }
        }}
      >
        <div className="rp-mod-head">
          <span className="rp-ico rp-tag-inject">▤</span>
          <b>上下文洞察</b>
          <span className="rp-more">展开 ↗</span>
        </div>
        {session.ctx ? (
          <>
            <div className="rp-util">
              <b>{ctxPct}%</b>
              <span>
                ≈{fmtTokens(session.ctx.tokens_est)} / {fmtTokens(ctxBudget)} 工作预算
                {session.ctx.model_context_window > 0
                  ? ` · 模型 ${fmtTokens(session.ctx.model_context_window)}`
                  : ""}{" "}
                · 第 {session.ctx.round} 轮 · {session.ctx.stage}
              </span>
            </div>
            <div className="rp-meter">
              <i style={{ width: `${ctxPct ?? 0}%` }} />
            </div>
          </>
        ) : (
          <div className="rp-util">
            <b>{messages}</b>
            <span>消息 · 工具调用 {calls} 次</span>
          </div>
        )}
        <div className="rp-mod-grid">
          <div className="rp-kv">
            <b>{session.turns.length} 轮</b>
            <span>模型轮次</span>
          </div>
          <div className="rp-kv">
            <b>{calls} 次</b>
            <span>工具调用</span>
          </div>
        </div>
        <div className="rp-events">
          {lastTrace && (
            <span className="rp-event">
              最近 <b>{lastTrace.name}</b>
              {lastTrace.running ? " 执行中" : lastTrace.ok ? " 完成" : " 失败"}
            </span>
          )}
          {session.ctx && session.ctx.compressed > 0 && (
            <span className="rp-event neg">压缩 <b>{session.ctx.compressed} 条</b></span>
          )}
          {session.running && <span className="rp-event">对话进行中</span>}
        </div>
        {insightsError && (
          <div className="rp-mod-line rp-warn" title={insightsError}>
            context_insights_session 不可用：{clip(insightsError, 70)}
          </div>
        )}
        {insightsData !== null && (
          <div className="rp-mod-line rp-ok">
            上下文投影：{clip(summarizeContextInsightsPayload(insightsData), 70)}
          </div>
        )}
        <div className="rp-mod-line rp-faint">检索/取全文调用 {retrievals} 次</div>
      </div>

      <div
        className="rp-mod"
        role="button"
        tabIndex={0}
        onClick={openResearchKnowledge}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            openResearchKnowledge();
          }
        }}
      >
        <div className="rp-mod-head">
          <span className="rp-ico rp-tag-tool">▱</span>
          <b>知识库</b>
          <span className="rp-more">详细 ↗</span>
        </div>
        {kbError ? (
          <div className="rp-mod-line rp-danger">{kbError}</div>
        ) : status ? (
          <>
            <div className="rp-big">
              {status.documents}
              <small>
                文档 · {status.chunks} 块 · 向量 {status.vectorChunks}
              </small>
            </div>
            <div className="rp-tags">
              {status.byKind.length === 0 && <span className="rp-tag">暂无分类</span>}
              {status.byKind.map((item) => (
                <span className="rp-tag on" key={item.kind}>
                  {kindLabel(item.kind)} {item.documents} / {item.chunks} 块
                </span>
              ))}
              <span className="rp-tag">{status.embedDim ? `dim ${status.embedDim}` : "维度未知"}</span>
            </div>
            <div className="rp-mini-docs">
              {recentDocs.length === 0 && <div className="rp-mod-line rp-faint">知识库暂无文档</div>}
              {recentDocs.map((doc) => (
                <div
                  className="rp-mini-doc"
                  key={doc.id}
                  onClick={(e) => {
                    e.stopPropagation();
                    onNavigate("research", { researchTarget: "knowledge", docId: doc.id });
                  }}
                >
                  <span className={`kb-kind kb-kind-${doc.kind}`}>{kindLabel(doc.kind)}</span>
                  <span className="t">{doc.title}</span>
                </div>
              ))}
            </div>
            <div className="rp-mod-line rp-faint">
              嵌入：{status.embedModel ?? "未配置"} ·{" "}
              {status.chunks === 0
                ? "暂无文献"
                : indexing
                  ? "正在自动索引…"
                  : status.vectorsReady
                    ? "索引就绪"
                    : "等待自动索引"}
            </div>
            {indexError && <div className="rp-mod-line rp-warn">{indexError}</div>}
          </>
        ) : (
          <div className="rp-mod-line rp-faint">{loading ? "加载知识库状态…" : "暂无知识库状态"}</div>
        )}
      </div>

      <div
        className="rp-mod"
        role="button"
        tabIndex={0}
        onClick={() => onNavigate("graph")}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            onNavigate("graph");
          }
        }}
      >
        <div className="rp-mod-head">
          <span className="rp-ico rp-tag-assist">☍</span>
          <b>知识图谱</b>
          <span className="rp-more">详细 ↗</span>
        </div>
        {graphError ? (
          <div className="rp-mod-line rp-danger">{graphError}</div>
        ) : graph ? (
          <>
            <div className="rp-mod-grid">
              <div className="rp-kv">
                <b>{graph.nodes.length}</b>
                <span>
                  节点{status && status.graphNodes > graph.nodes.length ? ` / 总 ${status.graphNodes}` : ""}
                </span>
              </div>
              <div className="rp-kv">
                <b>{graph.edges.length}</b>
                <span>
                  关系边{status && status.graphEdges > graph.edges.length ? ` / 总 ${status.graphEdges}` : ""}
                </span>
              </div>
            </div>
            <div className="rp-tags">
              {graphTypes.length === 0 && <span className="rp-tag">暂无节点</span>}
              {graphTypes.map(([type, count]) => (
                <span className="rp-tag" key={type}>
                  {NODE_TYPE_LABEL[type] ?? type} {count}
                </span>
              ))}
            </div>
            <div className="rp-mod-line rp-faint">点边回看 evidence_chunk_id 原文片段</div>
          </>
        ) : (
          <div className="rp-mod-line rp-faint">{loading ? "加载知识图谱…" : "暂无图谱数据"}</div>
        )}
      </div>

      <div
        className="rp-mod"
        role="button"
        tabIndex={0}
        onClick={openResearchInsight}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            openResearchInsight();
          }
        }}
      >
        <div className="rp-mod-head">
          <span className="rp-ico rp-tag-reason">✦</span>
          <b>洞察</b>
          <span className="rp-more">详细 ↗</span>
        </div>
        {lastAssistant ? (
          <div className="rp-mod-line">
            <b className="rp-strong">最新回复：</b>
            {clip(firstSentence(lastAssistant), 82)}
          </div>
        ) : (
          <div className="rp-mod-line rp-faint">当前会话还没有助手回复。</div>
        )}
        {lastError && <div className="rp-mod-line rp-danger">最新错误：{clip(lastError, 70)}</div>}
        <div className="rp-tags">
          {session.summaryData && <span className="rp-tag">检索候选 {session.summaryData.stats.total}</span>}
          {!session.summaryData && retrievals > 0 && <span className="rp-tag">检索调用 {retrievals}</span>}
          <span className="rp-tag on">全文 {fulltextCount}</span>
          {findings.length > 0 && <span className="rp-tag">发现 {findings.length}</span>}
        </div>
      </div>

      <div className="rp-brief-note">
        综合摘要：上下文洞察 / 知识库 / 知识图谱 / 洞察；点卡片或左侧“科研面板”进入详细内容。
      </div>
    </div>
  );
}
