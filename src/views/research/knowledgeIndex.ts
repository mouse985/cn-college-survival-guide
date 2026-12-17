import { clientDiag, knowledgeAutoIndex, knowledgeAutoSync } from "../../api";
import type { KnowledgeIngestSummary } from "../../api";

const EMPTY_SUMMARY: KnowledgeIngestSummary = {
  documents: 0,
  chunks: 0,
  embedded: 0,
  skipped: 0,
};

const syncInflight = new Map<string, Promise<KnowledgeIngestSummary>>();
const indexInflight = new Map<string, Promise<KnowledgeIngestSummary>>();

export function ensureKnowledgeAutoSync(
  sessionId: string,
  reason: string,
): Promise<KnowledgeIngestSummary> {
  if (!sessionId) return Promise.resolve(EMPTY_SUMMARY);
  const existing = syncInflight.get(sessionId);
  if (existing) return existing;
  let task: Promise<KnowledgeIngestSummary>;
  task = knowledgeAutoSync(sessionId)
    .then((summary) => {
      if (summary.documents > 0 || summary.chunks > 0 || summary.skipped > 0) {
        clientDiag(
          "knowledge-sync",
          `done session=${sessionId} reason=${reason} docs=${summary.documents} chunks=${summary.chunks} embedded=${summary.embedded} skipped=${summary.skipped}`,
        );
      }
      return summary;
    })
    .catch((err) => {
      clientDiag(
        "knowledge-sync",
        `fail session=${sessionId} reason=${reason} err=${String(err)}`,
      );
      throw err;
    })
    .finally(() => {
      syncInflight.delete(sessionId);
    });
  syncInflight.set(sessionId, task);
  return task;
}

export function ensureAutoVectorIndex(
  sessionId: string,
  reason: string,
): Promise<KnowledgeIngestSummary> {
  if (!sessionId) return Promise.resolve(EMPTY_SUMMARY);
  const existing = indexInflight.get(sessionId);
  if (existing) return existing;
  clientDiag("knowledge-index", `start session=${sessionId} reason=${reason}`);
  let task: Promise<KnowledgeIngestSummary>;
  task = knowledgeAutoIndex(sessionId)
    .then((summary) => {
      clientDiag(
        "knowledge-index",
        `done session=${sessionId} reason=${reason} docs=${summary.documents} chunks=${summary.chunks} embedded=${summary.embedded} skipped=${summary.skipped}`,
      );
      return summary;
    })
    .catch((err) => {
      clientDiag(
        "knowledge-index",
        `fail session=${sessionId} reason=${reason} err=${String(err)}`,
      );
      throw err;
    })
    .finally(() => {
      indexInflight.delete(sessionId);
    });
  indexInflight.set(sessionId, task);
  return task;
}
