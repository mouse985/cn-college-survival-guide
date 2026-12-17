import { useEffect, useLayoutEffect, useMemo, useState } from "react";
import { clientDiag, contextInsightsOverview, contextInsightsSession, contextInsightsTimeline } from "../../api";
import type { ResearchSessionView } from "./types";
import { DshContextView, DshOverviewPanel } from "./dsh-bridge/bridge";

interface Props {
  session: ResearchSessionView;
}

interface SessionBundle {
  timeline: unknown;
  headers: unknown;
  breakdown: unknown;
  tokenUsage: unknown;
  nodes: unknown[];
}

function jsonResponse(value: unknown, status = 200): Response {
  return new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function rangeParamOf(scope: unknown): string | undefined {
  const record = scope && typeof scope === "object" ? (scope as Record<string, unknown>) : null;
  const range = record?.range;
  if (typeof range === "string") return range;
  if (range && typeof range === "object") {
    const start = Number((range as Record<string, unknown>).start);
    const end = Number((range as Record<string, unknown>).end);
    if (Number.isFinite(start) && Number.isFinite(end)) return `custom:${start}:${end}`;
  }
  return undefined;
}

export default function ContextInsightsHost({ session }: Props) {
  const [tab, setTab] = useState<"session" | "overview">("session");
  const [refreshKey, setRefreshKey] = useState(0);
  const [bundle, setBundle] = useState<SessionBundle | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const sessionId = session.sessionId;

  useLayoutEffect(() => {
    const original = window.fetch.bind(window);
    window.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string"
        ? input
        : input instanceof URL
          ? input.toString()
          : input.url;
      if (!url.includes("dsh-context")) return original(input, init);
      const body = init?.body ? (() => {
        try { return JSON.parse(String(init.body)) as Record<string, unknown>; } catch { return {}; }
      })() : {};
      try {
        if (url.includes("/overview")) {
          const part = String(body.part ?? "");
          const range = rangeParamOf(body.scope);
          const payload = (await contextInsightsOverview(range)) as {
            revision?: string;
            pricingReady?: boolean;
            parts?: Record<string, unknown>;
          } | null;
          if (payload === null || typeof payload !== "object") {
            return jsonResponse({ ok: false, error: "context_insights_overview 返回为空" }, 502);
          }
          const parts = payload.parts ?? {};
          let detail: Record<string, unknown> = {};
          if (part === "summary") detail = (parts.summary as Record<string, unknown>) ?? {};
          else if (part === "days") detail = (parts.days as Record<string, unknown>) ?? {};
          else if (part === "page") detail = (parts.page as Record<string, unknown>) ?? {};
          else if (part === "projects") detail = (parts.projects as Record<string, unknown>) ?? {};
          else if (part === "tally") {
            const field = String(body.tally ?? "skills");
            const tally = (parts.tally as Record<string, unknown> | undefined)?.[field];
            detail = (tally as Record<string, unknown>) ?? { tally: { field, stats: [] } };
          }
          return jsonResponse({
            ok: true,
            value: {
              revision: payload.revision ?? "real",
              pricingReady: payload.pricingReady === true,
              ...detail,
            },
          });
        }
        if (url.includes("/skills")) {
          return jsonResponse({ ok: true, value: { skills: [] } });
        }
        return jsonResponse({ ok: true, value: null });
      } catch (err) {
        return jsonResponse({ ok: false, error: String(err) }, 500);
      }
    }) as typeof window.fetch;
    return () => { window.fetch = original; };
  }, [refreshKey]);

  useEffect(() => {
    if (!sessionId) {
      setBundle(null);
      setError(null);
      setLoading(false);
      return;
    }
    let alive = true;
    setBundle(null);
    setLoading(true);
    setError(null);
    Promise.allSettled([
      contextInsightsTimeline(sessionId),
      contextInsightsSession(sessionId),
    ]).then(([timelineRes, sessionRes]) => {
      if (!alive) return;
      const sessionPayload = sessionRes.status === "fulfilled"
        ? (sessionRes.value as Record<string, unknown> | null)
        : null;
      let timeline: unknown = timelineRes.status === "fulfilled" ? timelineRes.value : null;
      if (timeline === null && sessionPayload !== null) timeline = sessionPayload.timeline ?? null;
      if (timelineRes.status === "rejected" && sessionRes.status === "rejected") {
        setBundle(null);
        const message = `读取会话上下文失败：${String(timelineRes.reason)}`;
        setError(message);
        setLoading(false);
        clientDiag("context-insights", `session=${sessionId} err=${String(timelineRes.reason)}`);
        return;
      }
      const nodes = sessionPayload && Array.isArray(sessionPayload.conversationNodes)
        ? (sessionPayload.conversationNodes as unknown[])
        : [];
      setBundle({
        timeline,
        headers: sessionPayload?.headers ?? { headers: [] },
        breakdown: sessionPayload?.breakdown ?? null,
        tokenUsage: sessionPayload?.tokenUsage ?? null,
        nodes,
      });
      setLoading(false);
    });
    return () => { alive = false; };
  }, [sessionId, refreshKey, session.turns.length, session.running]);

  useEffect(() => {
    if (!session.running || !sessionId) return;
    const timer = window.setInterval(() => setRefreshKey((n) => n + 1), 5000);
    return () => window.clearInterval(timer);
  }, [session.running, sessionId]);

  const useProjection = useMemo(() => {
    const timeline = bundle?.timeline ?? null;
    const headers = bundle?.headers ?? { headers: [] };
    const breakdown = bundle?.breakdown ?? null;
    const tokenUsage = bundle?.tokenUsage ?? null;
    return (key: string): unknown => {
      switch (key) {
        case "contextTimeline": return timeline;
        case "contextHeaders": return headers;
        case "contextBreakdown": return breakdown;
        case "tokenUsage": return tokenUsage;
        default: return null;
      }
    };
  }, [bundle]);

  const useChat = useMemo(() => {
    const nodes = bundle?.nodes ?? [];
    return <T,>(selector: (snapshot: unknown) => T): T => selector({ legacy: { nodes } });
  }, [bundle]);

  return (
    <div className="rp-view kg-root ci-host">
      <div className="rp-view-head">
        <div className="rp-crumb">
          <b>上下文洞察</b>
          <span>{session.title || session.need || (sessionId ? sessionId : "未选择会话")}</span>
        </div>
        <div className="rp-actions">
          <button type="button" className="rp-btn ghost" onClick={() => setRefreshKey((n) => n + 1)}>
            刷新
          </button>
          <div className="ci-tabs" role="group">
            <button type="button" className={tab === "session" ? "on" : ""} onClick={() => setTab("session")}>
              会话上下文
            </button>
            <button type="button" className={tab === "overview" ? "on" : ""} onClick={() => setTab("overview")}>
              跨会话洞察
            </button>
          </div>
        </div>
      </div>
      <div className="ci-stage">
        {tab === "session" ? (
          !sessionId ? (
            <div className="ci-notice">当前没有选中的科研会话。请在左侧选择或新建会话后查看上下文洞察。</div>
          ) : error ? (
            <div className="ci-notice">读取上下文失败：{error}</div>
          ) : loading && bundle === null ? (
            <div className="ci-notice">正在读取上下文快照…</div>
          ) : (
            <div className="ci-session">
              <DshContextView
                key={sessionId}
                sessionId={sessionId}
                useProjection={useProjection}
                useChat={useChat}
              />
            </div>
          )
        ) : (
          <div className="ci-overview">
            <DshOverviewPanel useSessions={undefined} />
          </div>
        )}
      </div>
    </div>
  );
}
