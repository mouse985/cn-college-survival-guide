import { useCallback, useEffect, useRef, useState } from "react";
import {
  clientDiag,
  knowledgeDocuments,
  knowledgeImport,
  knowledgeReindex,
  knowledgeStatus,
} from "../../api";
import type {
  KnowledgeDocument,
  KnowledgeIngestSummary,
  KnowledgeStatus,
} from "../../api";
import type {
  ResearchNavigateOptions,
  ResearchPanelTarget,
  ResearchSessionView,
  ResearchViewKey,
} from "./types";
import ResearchInsightPanel from "./ResearchInsightPanel";
import KnowledgeBasePanel, { type KnowledgeActionKind } from "./KnowledgeBasePanel";
import { ensureAutoVectorIndex, ensureKnowledgeAutoSync } from "./knowledgeIndex";

interface Props {
  session: ResearchSessionView;
  target: ResearchPanelTarget;
  focusDocId?: string | null;
  focusChunkId?: string | null;
  onNavigate: (view: ResearchViewKey, opts?: ResearchNavigateOptions) => void;
}

export default function ResearchPanel({
  session,
  target,
  focusDocId,
  focusChunkId,
  onNavigate,
}: Props) {
  const [status, setStatus] = useState<KnowledgeStatus | null>(null);
  const [docs, setDocs] = useState<KnowledgeDocument[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [selectedDocId, setSelectedDocId] = useState<string | null>(null);
  const [detailFocusToken, setDetailFocusToken] = useState(0);
  const [knowledgeScrollToken, setKnowledgeScrollToken] = useState(
    target === "knowledge" ? 1 : 0,
  );
  const [action, setAction] = useState<KnowledgeActionKind | null>(null);
  const [actionMessage, setActionMessage] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [tick, setTick] = useState(0);
  const [indexing, setIndexing] = useState(false);
  const [indexError, setIndexError] = useState<string | null>(null);
  const appliedFocusRef = useRef<string | null>(null);
  const autoIndexKeyRef = useRef("");
  const statusSessionRef = useRef<string | null>(null);
  const sessionId = session.sessionId;

  useEffect(() => {
    if (!session.running) return;
    const timer = window.setInterval(() => setTick((n) => n + 1), 5000);
    return () => window.clearInterval(timer);
  }, [session.running]);

  const loadKnowledge = useCallback(
    async (silent = false) => {
      if (!sessionId) {
        statusSessionRef.current = null;
        setStatus(null);
        setDocs([]);
        setError(null);
        setLoading(false);
        return;
      }
      if (!silent) setLoading(true);
      try {
        let syncError: string | null = null;
        try {
          await ensureKnowledgeAutoSync(sessionId, silent ? "panel-poll" : "panel");
        } catch (err) {
          syncError = `自动同步知识库失败：${String(err)}`;
          clientDiag("research-panel", `sync session=${sessionId} err=${String(err)}`);
        }
        const [nextStatus, nextDocs] = await Promise.all([
          knowledgeStatus(sessionId),
          knowledgeDocuments(undefined, sessionId),
        ]);
        statusSessionRef.current = sessionId;
        setStatus(nextStatus);
        setDocs(nextDocs);
        setError(silent ? null : syncError);
      } catch (err) {
        setError(`读取知识库失败：${String(err)}`);
        clientDiag("research-panel", `load session=${sessionId} err=${String(err)}`);
      } finally {
        if (!silent) setLoading(false);
      }
    },
    [sessionId],
  );

  useEffect(() => {
    appliedFocusRef.current = null;
    setSelectedDocId(null);
    setStatus(null);
    setDocs([]);
    setError(null);
    setTick(0);
    setIndexing(false);
    setIndexError(null);
    autoIndexKeyRef.current = "";
    statusSessionRef.current = null;
  }, [sessionId]);

  useEffect(() => {
    if (!sessionId || statusSessionRef.current !== sessionId) return;
    if (!status) return;
    const modelMismatch = !!(
      status.configuredEmbedModel &&
      status.embedModel &&
      status.configuredEmbedModel !== status.embedModel
    );
    const needsIndex = !status.vectorsReady || status.pendingVectors > 0 || modelMismatch;
    if (!needsIndex) return;
    if (status.chunks === 0 && !modelMismatch && status.pendingVectors === 0) return;
    const key = `${sessionId}:${status.chunks}:${status.vectorChunks}:${status.pendingVectors}:${status.embedModel ?? ""}:${status.configuredEmbedModel ?? ""}`;
    if (autoIndexKeyRef.current === key) return;
    autoIndexKeyRef.current = key;
    let cancelled = false;
    setIndexing(true);
    setIndexError(null);
    void ensureAutoVectorIndex(sessionId, `panel:${sessionId}`)
      .then(() => {
        if (cancelled) return;
        setIndexing(false);
        void loadKnowledge(true);
      })
      .catch((err) => {
        if (cancelled) return;
        setIndexing(false);
        setIndexError(`向量索引自动建立失败：${String(err)}`);
      });
    return () => {
      cancelled = true;
    };
  }, [sessionId, status, loadKnowledge]);

  useEffect(() => {
    void loadKnowledge(false);
  }, [loadKnowledge]);

  useEffect(() => {
    if (tick <= 0) return;
    void loadKnowledge(true);
  }, [tick, loadKnowledge]);

  useEffect(() => {
    if (target === "knowledge") setKnowledgeScrollToken((n) => n + 1);
  }, [target]);

  useEffect(() => {
    if (docs.length === 0) return;
    if (focusDocId && appliedFocusRef.current !== focusDocId) {
      appliedFocusRef.current = focusDocId;
      setSelectedDocId(focusDocId);
      setDetailFocusToken((n) => n + 1);
      return;
    }
    if (!selectedDocId) setSelectedDocId(docs[0].id);
  }, [docs, focusDocId, selectedDocId]);

  const openDoc = useCallback(
    (docId: string) => {
      setSelectedDocId(docId);
      setDetailFocusToken((n) => n + 1);
    },
    [],
  );

  const runAction = (kind: KnowledgeActionKind, fn: () => Promise<KnowledgeIngestSummary>) => {
    if (action) return;
    setAction(kind);
    setActionMessage(null);
    setActionError(null);
    void fn()
      .then((summary) => {
        setActionMessage(
          `完成：文档 ${summary.documents} · 块 ${summary.chunks} · 已向量化 ${summary.embedded} · 跳过 ${summary.skipped}`,
        );
        return loadKnowledge();
      })
      .catch((err) => {
        setActionError(`操作失败：${String(err)}`);
        clientDiag("research-panel", `action=${kind} err=${String(err)}`);
      })
      .finally(() => setAction(null));
  };

  return (
    <div className="rp-view">
      <div className="rp-view-head">
        <div className="rp-crumb">
          <button type="button" onClick={() => onNavigate("chat")}>
            科研助手
          </button>
          <span>/</span>
          <b>科研面板</b>
        </div>
        <div className="rp-actions">
          <span className="rp-pill">洞察 + 知识库</span>
        </div>
      </div>
      <div className="rp-scroll">
        <div className="rp-content">
          <div className="rp-merged">
            <ResearchInsightPanel
              session={session}
              docs={docs}
              docsLoading={loading}
              docsError={error}
              onOpenDoc={openDoc}
            />
            <KnowledgeBasePanel
              status={status}
              docs={docs}
              loading={loading}
              error={error}
              action={action}
              actionMessage={actionMessage}
              actionError={actionError}
              indexing={indexing}
              indexError={indexError}
              onImport={() => runAction("import", () => knowledgeImport(undefined, sessionId ?? undefined))}
              onReindex={() => runAction("reindex", () => knowledgeReindex(sessionId ?? undefined))}
              onRetry={() => void loadKnowledge()}
              sessionId={sessionId ?? undefined}
              selectedDocId={selectedDocId}
              onSelectDoc={setSelectedDocId}
              detailFocusToken={detailFocusToken}
              knowledgeScrollToken={knowledgeScrollToken}
              focusChunkId={focusChunkId ?? null}
              onOpenGraph={(docId) => onNavigate("graph", { graphNodeId: docId })}
            />
          </div>
        </div>
      </div>
    </div>
  );
}
