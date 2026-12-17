import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  knowledgeDocChunks,
  knowledgeSearch,
} from "../../api";
import type {
  KnowledgeChunk,
  KnowledgeDocument,
  KnowledgeStatus,
  LiteratureExcerpt,
} from "../../api";

export type KnowledgeActionKind = "import" | "reindex";

interface Props {
  sessionId?: string;
  status: KnowledgeStatus | null;
  docs: KnowledgeDocument[];
  loading: boolean;
  error: string | null;
  action: KnowledgeActionKind | null;
  actionMessage: string | null;
  actionError: string | null;
  indexing?: boolean;
  indexError?: string | null;
  onImport: () => void;
  onReindex: () => void;
  onRetry: () => void;
  selectedDocId: string | null;
  onSelectDoc: (docId: string) => void;
  detailFocusToken: number;
  knowledgeScrollToken: number;
  focusChunkId?: string | null;
  onOpenGraph: (docId: string) => void;
}

const KIND_LABEL: Record<string, string> = {
  fulltext: "全文",
  pool_summary: "池摘要",
  local_import: "本地导入",
};

const KIND_FILTERS: Array<[string, string]> = [
  ["all", "全部"],
  ["fulltext", "全文"],
  ["pool_summary", "池摘要"],
  ["local_import", "本地导入"],
];

function kindLabel(kind: string): string {
  return KIND_LABEL[kind] ?? kind;
}

function kindClass(kind: string): string {
  if (kind === "fulltext") return "kb-kind kb-kind-fulltext";
  if (kind === "pool_summary") return "kb-kind kb-kind-pool";
  if (kind === "local_import") return "kb-kind kb-kind-upload";
  return "kb-kind";
}

function escapeRegExp(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function highlightText(text: string, query: string): ReactNode {
  const words = query
    .trim()
    .toLowerCase()
    .split(/\s+/)
    .filter((word) => word.length >= 2);
  if (words.length === 0) return text;
  const wanted = new Set(words);
  const regex = new RegExp(`(${words.map(escapeRegExp).join("|")})`, "gi");
  const parts = text.split(regex);
  return parts.map((part, index) =>
    wanted.has(part.toLowerCase()) ? <mark key={index}>{part}</mark> : <span key={index}>{part}</span>,
  );
}

function paraLabel(start: number | null, end: number | null): string {
  if (start === null && end === null) return "—";
  if (start !== null && end !== null && start !== end) return `${start}–${end}`;
  return String(start ?? end);
}

export default function KnowledgeBasePanel({
  sessionId,
  status,
  docs,
  loading,
  error,
  action,
  actionMessage,
  actionError,
  indexing = false,
  indexError = null,
  onImport,
  onReindex,
  onRetry,
  selectedDocId,
  onSelectDoc,
  detailFocusToken,
  knowledgeScrollToken,
  focusChunkId = null,
  onOpenGraph,
}: Props) {
  const [kindFilter, setKindFilter] = useState("all");
  const [query, setQuery] = useState("");
  const [lastQuery, setLastQuery] = useState("");
  const [hits, setHits] = useState<LiteratureExcerpt[]>([]);
  const [searched, setSearched] = useState(false);
  const [searching, setSearching] = useState(false);
  const [searchError, setSearchError] = useState<string | null>(null);
  const [chunks, setChunks] = useState<KnowledgeChunk[]>([]);
  const [chunksLoading, setChunksLoading] = useState(false);
  const [chunksError, setChunksError] = useState<string | null>(null);

  const paneRef = useRef<HTMLDivElement | null>(null);
  const detailRef = useRef<HTMLDivElement | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const targetChunkRef = useRef<HTMLDivElement | null>(null);

  const docById = useMemo(() => {
    const map = new Map<string, KnowledgeDocument>();
    for (const doc of docs) map.set(doc.id, doc);
    return map;
  }, [docs]);

  const kindFilters = useMemo(() => {
    const list = [...KIND_FILTERS];
    for (const item of status?.byKind ?? []) {
      if (!list.some(([key]) => key === item.kind)) list.push([item.kind, kindLabel(item.kind)]);
    }
    return list;
  }, [status]);

  const filteredDocs = useMemo(
    () => (kindFilter === "all" ? docs : docs.filter((doc) => doc.kind === kindFilter)),
    [docs, kindFilter],
  );

  const selectedDoc = selectedDocId ? docById.get(selectedDocId) ?? null : null;

  useEffect(() => {
    if (!selectedDocId) {
      setChunks([]);
      setChunksError(null);
      return;
    }
    let cancelled = false;
    setChunks([]);
    setChunksLoading(true);
    setChunksError(null);
    void knowledgeDocChunks(selectedDocId, sessionId)
      .then((list) => {
        if (cancelled) return;
        setChunks(list);
      })
      .catch((err) => {
        if (cancelled) return;
        setChunksError(`读取文档文本块失败：${String(err)}`);
      })
      .finally(() => {
        if (!cancelled) setChunksLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [selectedDocId, sessionId]);

  useEffect(() => {
    if (detailFocusToken <= 0) return;
    requestAnimationFrame(() => {
      detailRef.current?.scrollIntoView({ behavior: "smooth", block: "center" });
    });
  }, [detailFocusToken, selectedDocId]);

  useEffect(() => {
    if (!focusChunkId || chunksLoading) return;
    if (!chunks.some((chunk) => chunk.id === focusChunkId)) return;
    requestAnimationFrame(() => {
      targetChunkRef.current?.scrollIntoView({ behavior: "smooth", block: "center" });
    });
  }, [focusChunkId, chunks, chunksLoading]);

  useEffect(() => {
    if (knowledgeScrollToken <= 0) return;
    paneRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
    const timer = window.setTimeout(() => searchInputRef.current?.focus(), 300);
    return () => window.clearTimeout(timer);
  }, [knowledgeScrollToken]);

  const runSearch = () => {
    const q = query.trim();
    if (!q) {
      setSearchError("请输入检索词");
      setHits([]);
      setSearched(true);
      return;
    }
    setSearching(true);
    setSearchError(null);
    setLastQuery(q);
    void knowledgeSearch({
      query: q,
      mode: "hybrid",
      limit: 8,
      kinds: kindFilter === "all" ? undefined : [kindFilter],
      sessionId,
    })
      .then((result) => {
        setHits(result);
        setSearched(true);
      })
      .catch((err) => {
        setHits([]);
        setSearched(true);
        setSearchError(`混合检索失败：${String(err)}`);
      })
      .finally(() => setSearching(false));
  };

  const busy = action !== null || loading || indexing;
  const indexReady = status?.vectorsReady === true;
  const emptyIndex = !status || status.chunks === 0;

  return (
    <div className="knowledge-pane" ref={paneRef}>
      <div className="rp-card">
        <div className="rp-card-head">
          <h3>知识库</h3>
          <span className="rp-sub">当前会话独立知识库 · 自动同步全文 / 池摘要 / 上传文件</span>
          <div className="rp-card-right">
            <span className={`rp-pill ${indexing ? "green" : indexReady ? "green" : emptyIndex ? "" : "amber"}`}>
              {status
                ? indexing
                  ? "正在自动索引…"
                  : indexReady
                    ? "向量索引已就绪"
                    : status.chunks === 0
                      ? "暂无文献"
                      : "索引待建立"
                : "状态未知"}
            </span>
          </div>
        </div>
        <div className="kb-actions">
          <button type="button" className="rp-btn" onClick={onImport} disabled={busy}>
            {action === "import" ? "导入中…" : "＋ 导入文献"}
          </button>
          <button type="button" className="rp-btn ghost" onClick={onReindex} disabled={busy}>
            {action === "reindex" ? "重建中…" : "重建索引"}
          </button>
          <button type="button" className="rp-chip-btn" onClick={onRetry} disabled={busy}>
            刷新
          </button>
        </div>
        {actionMessage && <div className="kb-action ok">{actionMessage}</div>}
        {actionError && <div className="kb-action err">{actionError}</div>}
        {indexError && <div className="kb-action err">{indexError}</div>}
        {error && (
          <div className="kb-action err">
            {error}{" "}
            <button type="button" className="rp-chip-btn" onClick={onRetry}>
              重试
            </button>
          </div>
        )}
        {status && (
          <>
            <div className="kb-top">
              <div className="kb-cell">
                <b>{status.documents} 文档</b>
                <span>按 kind 分类统计</span>
              </div>
              <div className="kb-cell">
                <b className="jade">{status.chunks} 块</b>
                <span>FTS5 + sqlite-vec 双索引</span>
              </div>
              <div className="kb-cell">
                <b>
                  {status.graphNodes} / {status.graphEdges}
                </b>
                <span>图谱节点 / 关系边</span>
              </div>
              <div className="kb-cell">
                <b title={status.embedModel ?? ""}>{status.embedModel ?? "未配置"}</b>
                <span>{status.embedDim ? `dim ${status.embedDim} · 模型设置可改` : "维度未知"}</span>
              </div>
              <div className="kb-cell">
                <b className={indexReady ? "jade" : status.chunks > 0 && !indexing ? "warn" : ""}>
                  {status.vectorsReady
                    ? "已索引"
                    : status.chunks === 0
                      ? "—"
                      : indexing
                        ? "建立中…"
                        : `${status.vectorChunks}/${status.chunks}`}
                </b>
                <span>
                  {status.vectorsReady
                    ? "向量与文本块一致"
                    : status.chunks === 0
                      ? "导入或取回全文后自动索引"
                      : indexing
                        ? "正在补齐缺失向量…"
                        : "等待自动索引或重建"}
                </span>
              </div>
              <div className="kb-cell">
                <b>{status.byKind.length} 类</b>
                <span>
                  {status.byKind.map((item) => `${kindLabel(item.kind)} ${item.documents}`).join(" · ") || "暂无分类"}
                </span>
              </div>
            </div>
            {status.documents === 0 && !loading && (
              <div className="kb-empty-guide">
                当前会话知识库为空：科研文献池、上传文件与取回全文会自动同步入库，无需手动同步；本地导入需先在模型设置配置嵌入模型。
              </div>
            )}
          </>
        )}
      </div>

      <div className="rp-card">
        <div className="rp-card-head">
          <h3>混合检索</h3>
          <span className="rp-sub">FTS5 BM25 + sqlite-vec KNN → RRF</span>
        </div>
        <div className="kb-search-box">
          <input
            ref={searchInputRef}
            value={query}
            placeholder="输入问题，检索已入库全文 / 池摘要 / 本地导入"
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") runSearch();
            }}
          />
          <button type="button" className="rp-btn" onClick={runSearch} disabled={searching}>
            {searching ? "检索中…" : "检索"}
          </button>
        </div>
        <div className="kb-search-meta">
          {searchError
            ? searchError
            : searched
              ? `命中 ${hits.length} 个片段${hits[0] ? ` · 顶层分数 ${hits[0].score.toFixed(4)}` : ""}`
              : "输入问题执行混合检索；嵌入 API 未配置时会明确报错，不静默降级。"}
        </div>
        {hits.map((hit) => {
          const doc = docById.get(hit.docId);
          return (
            <div className="kb-hit" key={`${hit.chunkId}-${hit.docId}`}>
              <div className="kb-hit-title">
                {hit.title}
                <span className={doc ? kindClass(doc.kind) : "kb-kind"} style={{ marginLeft: "auto" }}>
                  {doc ? kindLabel(doc.kind) : "未知类型"}
                </span>
              </div>
              <div className="kb-hit-meta">
                {[hit.authors, hit.year ?? "", hit.venue, hit.section ? `§${hit.section}` : "", hit.page ? `p.${hit.page}` : ""]
                  .filter(Boolean)
                  .join(" · ")}
                {` · RRF ${hit.score.toFixed(4)}`}
              </div>
              <div className="kb-hit-excerpt">{highlightText(hit.text, lastQuery)}</div>
              <div className="kb-hit-foot">
                <span className="rp-pill">doc={hit.docId}</span>
                <span className="rp-pill green">引用键 {hit.citationKey}</span>
                {hit.matchBasis && <span className="rp-pill">命中 {hit.matchBasis}</span>}
                {hit.locator && <span className="rp-pill">定位 {hit.locator}</span>}
                <button type="button" className="rp-chip-btn" onClick={() => onOpenGraph(hit.docId)}>
                  在图谱定位 ↗
                </button>
                <button type="button" className="rp-chip-btn" onClick={() => onSelectDoc(hit.docId)}>
                  查看文档
                </button>
              </div>
            </div>
          );
        })}
        {searched && !searching && !searchError && hits.length === 0 && (
          <div className="rp-empty">没有命中；请调整检索词或检查嵌入 API 配置。</div>
        )}
      </div>

      <div className="rp-card">
        <div className="rp-card-head">
          <h3>文档</h3>
          <span className="rp-sub">按 kind 过滤 · 点卡片切换详情</span>
          <div className="rp-card-right">
            {kindFilters.map(([key, label]) => (
              <button
                type="button"
                key={key}
                className={`rp-filter-btn ${kindFilter === key ? "on" : ""}`}
                onClick={() => setKindFilter(key)}
              >
                {label}
              </button>
            ))}
          </div>
        </div>
        {loading && docs.length === 0 ? (
          <div className="rp-empty">加载知识库文档…</div>
        ) : filteredDocs.length === 0 ? (
          <div className="rp-empty">
            {docs.length === 0 ? "当前会话知识库暂无文档；文献池、上传文件或全文入库后会自动同步显示。" : "该类型暂无文档"}
          </div>
        ) : (
          <div className="kb-doc-grid">
            {filteredDocs.map((doc) => (
              <button
                type="button"
                key={doc.id}
                className={`kb-doc-item ${doc.id === selectedDocId ? "on" : ""}`}
                onClick={() => onSelectDoc(doc.id)}
                title={doc.title}
              >
                <div className="kb-dt">{doc.title}</div>
                <div className="kb-dm">
                  <span className={kindClass(doc.kind)}>{kindLabel(doc.kind)}</span>
                  <span>
                    {doc.year ?? "年份未知"} · {doc.venue || doc.source || "来源未知"}
                  </span>
                </div>
              </button>
            ))}
          </div>
        )}
      </div>

      <div className="rp-card" ref={detailRef}>
        <div className="rp-card-head">
          <h3>文档详情</h3>
          <span className="rp-sub">{selectedDoc ? selectedDoc.title : selectedDocId ?? "未选择文档"}</span>
          <div className="rp-card-right">
            {selectedDoc && <span className="rp-pill">{selectedDoc.status || "状态未知"}</span>}
          </div>
        </div>
        {!selectedDocId ? (
          <div className="rp-empty">在上方文档列表或检索结果中选择一篇文档，查看元数据与文本块。</div>
        ) : (
          <div className="kb-detail">
            <div className="kb-detail-title">
              <b>{selectedDoc?.title ?? selectedDocId}</b>
              {selectedDoc && <span className={kindClass(selectedDoc.kind)}>{kindLabel(selectedDoc.kind)}</span>}
            </div>
            {selectedDoc && (
              <>
                <div className="kb-meta-grid">
                  <span>
                    作者：<b>{selectedDoc.authors || "—"}</b>
                  </span>
                  <span>
                    年份 / venue：<b>{selectedDoc.year ?? "—"} · {selectedDoc.venue || "—"}</b>
                  </span>
                  <span>
                    DOI：<b>{selectedDoc.doi || "—"}</b>
                  </span>
                  <span>
                    来源：<b>{selectedDoc.source || "—"}</b>
                  </span>
                  <span>
                    内容指纹：<b>{selectedDoc.contentHash ? selectedDoc.contentHash.slice(0, 16) : "—"}</b>
                  </span>
                  <span>
                    会话 / 原文路径：
                    <b>{selectedDoc.sessionId || selectedDoc.originalPath || selectedDoc.sourceUrl || "—"}</b>
                  </span>
                </div>
                {selectedDoc.metaJson && selectedDoc.metaJson !== "{}" && (
                  <div className="kb-meta-json">meta：{selectedDoc.metaJson}</div>
                )}
              </>
            )}
            <div className="kb-sub">文本块（{chunks.length}）</div>
            {chunksError ? (
              <div className="rp-empty rp-danger">{chunksError}</div>
            ) : chunksLoading ? (
              <div className="rp-empty">加载文本块…</div>
            ) : chunks.length === 0 ? (
              <div className="rp-empty">该文档暂无文本块。</div>
            ) : (
              <div className="kb-chunk-list">
                {chunks.map((chunk) => (
                  <div
                    className={`kb-chunk ${chunk.id === focusChunkId ? "target" : ""}`}
                    key={chunk.id}
                    ref={chunk.id === focusChunkId ? targetChunkRef : undefined}
                  >
                    <div className="kb-ch">
                      <span>{chunk.id}</span>
                      {chunk.section && <span>· {chunk.section}</span>}
                      {chunk.page !== null && <span>· p.{chunk.page}</span>}
                      <span>· 段落 {paraLabel(chunk.paraStart, chunk.paraEnd)}</span>
                      <span style={{ marginLeft: "auto" }}>tokens ≈ {chunk.tokens}</span>
                    </div>
                    <div>{highlightText(chunk.text, lastQuery)}</div>
                  </div>
                ))}
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
