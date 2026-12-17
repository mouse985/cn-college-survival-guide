import { useEffect, useState } from "react";
import type { Activity, SurveyQueueSnapshot, SurveyStatus } from "../types";
import {
  getSurveyQueue,
  startSurveyQueue,
  stopSurveyQueue,
  surveyStatus,
} from "../api";
import { confirmDialog } from "../dialog";
import { pushBackHandler } from "../backNav";

interface Props {
  uid: string;
  courseName: string;
  /** 来自课程扫描的 activeType=14 活动，本页进入时不发列表请求 */
  surveys: Activity[];
  onBack: () => void;
}

type Tone = "live" | "ok" | "end" | "failed";

/** 提交失败只存活于本次会话：不做本地持久化，切页即清 */
type Failures = Record<string, string>;

/**
 * 问卷页
 *
 * 列表本来就随课程扫描带下来（0 请求），只有点「刷新状态」才逐份拉问卷页：
 * 服务端活动列表不返回本人作答状态，这是唯一途径。
 * 作答启动 `:core` 的问卷队列（`startSurveyQueue`），进度轮询快照，提交不可撤销。
 */
export default function SurveyPage({ uid, courseName, surveys, onBack }: Props) {
  /** 云端判定结果：url → 状态 */
  const [statuses, setStatuses] = useState<Record<string, SurveyStatus>>({});
  const [checkedAt, setCheckedAt] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** 提交失败的条目：url → 原因 */
  const [failures, setFailures] = useState<Failures>({});
  /** 当前/最近一次作答的问卷 url */
  const [activeUrl, setActiveUrl] = useState<string | null>(null);
  /** url → `:core` 发布的最新快照 */
  const [queues, setQueues] = useState<Record<string, SurveyQueueSnapshot>>({});
  const [polling, setPolling] = useState(false);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);

  useEffect(() => pushBackHandler(onBack), [onBack]);

  // `:core` 每秒发布一次快照，队列结束后停止轮询
  useEffect(() => {
    if (!polling || activeUrl === null) return;
    let alive = true;
    const tick = async () => {
      try {
        const next = await getSurveyQueue(uid, activeUrl);
        if (!alive) return;
        if (next === null) {
          setPolling(false);
          setMsg({ ok: false, text: "核心进程已重启，本轮作答进度已丢失" });
          return;
        }
        setQueues((prev) => ({ ...prev, [activeUrl]: next }));
        if (next.submitted || next.already) {
          setStatuses((prev) => ({
            ...prev,
            [activeUrl]: {
              url: activeUrl,
              answered: true,
              ended: false,
              error: null,
            },
          }));
        }
        if (next.finished) {
          setPolling(false);
          setMsg({
            ok: next.submitted || next.already,
            text: next.error
              ? next.error
              : next.already
                ? "这份问卷之前已提交，已标记为已提交"
                : next.submitted
                  ? `问卷已提交：${next.answered}/${next.total} 题`
                  : next.stopped
                    ? "已停止，本轮未提交"
                    : "作答结束，未提交",
          });
        }
      } catch {
        // 轮询失败不打扰用户，下一轮重试
      }
    };
    void tick();
    const timer = window.setInterval(() => void tick(), 1000);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, [polling, activeUrl, uid]);

  const title = (s: Activity): string => s.name_one || s.name_two || "问卷";

  /** 判定过的条数：状态栏显示「已判定 x/N」 */
  const judged = surveys.filter((s) => statuses[s.url] !== undefined).length;

  /**
   * 刷新状态
   *
   * 只判定「还在进行、且没判定过已提交/已结束」的问卷：已提交的不重复请求。
   * 一份都没有时不发命令，避免空跑。
   */
  const refresh = async () => {
    const urls = surveys
      .filter((s) => s.group_id === 1 && s.url !== "")
      .map((s) => s.url)
      .filter((u) => statuses[u]?.answered !== true && statuses[u]?.ended !== true);
    if (urls.length === 0) {
      setMsg({ ok: true, text: "没有需要判定的问卷" });
      return;
    }
    setBusy(true);
    setError(null);
    setMsg(null);
    try {
      const list = await surveyStatus(uid, urls);
      setStatuses((prev) => {
        const next = { ...prev };
        for (const s of list) next[s.url] = s;
        return next;
      });
      setCheckedAt(Date.now());
    } catch (e) {
      // 限流会整轮报错：不返回半份结果，界面保持上一次判定
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const answer = async (s: Activity) => {
    if (polling) return;
    const ok = await confirmDialog({
      title: "AI 作答提交",
      message: `确定作答「${title(s)}」？提交后不可撤销。`,
      confirmText: "继续",
    });
    if (!ok) return;
    setActiveUrl(s.url);
    setMsg(null);
    setFailures((prev) => {
      const next = { ...prev };
      delete next[s.url];
      return next;
    });
    try {
      const next = await startSurveyQueue(uid, s.url, courseName);
      setQueues((prev) => ({ ...prev, [s.url]: next }));
      setPolling(true);
    } catch (e) {
      const text = String(e);
      setFailures((prev) => ({ ...prev, [s.url]: text }));
      setMsg({ ok: false, text });
    }
  };

  /** 停止本轮问卷：worker 在题目之间收尾，本轮不提交 */
  const stop = async (s: Activity) => {
    try {
      const next = await stopSurveyQueue(uid, s.url);
      if (next !== null) {
        setQueues((prev) => ({ ...prev, [s.url]: next }));
      }
    } catch (e) {
      setMsg({ ok: false, text: String(e) });
    }
  };

  /** 已结束优先于进行中：页面明确给了 ended 就不再提供作答 */
  const isEnded = (s: Activity): boolean =>
    s.group_id !== 1 || statuses[s.url]?.ended === true;
  const isAnswered = (s: Activity): boolean => statuses[s.url]?.answered === true;

  const pending = surveys.filter((s) => !isAnswered(s) && !isEnded(s));
  const answered = surveys.filter(isAnswered);
  const ended = surveys.filter((s) => !isAnswered(s) && isEnded(s));

  const pill = (s: Activity): { tone: Tone; text: string } => {
    if (isAnswered(s)) return { tone: "ok", text: "已提交" };
    if (isEnded(s)) return { tone: "end", text: "已结束" };
    if (failures[s.url] !== undefined) return { tone: "failed", text: "提交失败" };
    if (statuses[s.url] === undefined) return { tone: "end", text: "待判定" };
    return { tone: "live", text: "进行中" };
  };

  const renderItem = (s: Activity) => {
    const p = pill(s);
    const fail = failures[s.url];
    const state = statuses[s.url];
    const queue = queues[s.url];
    const isRunning = queue?.running === true;
    const queueText =
      queue === undefined
        ? null
        : isRunning
          ? `已答 ${queue.answered}/${queue.total} 题`
          : queue.submitted
            ? `已提交 ${queue.answered}/${queue.total} 题`
            : queue.stopped
              ? "已停止，本轮未提交"
              : "作答结束，未提交";
    return (
      <div
        className="activity-row"
        key={s.url !== "" ? s.url : String(s.id)}
        style={!isRunning && (isAnswered(s) || isEnded(s)) ? { opacity: 0.68 } : undefined}
      >
        <div className="activity-head">
          <span className="event-title">{title(s)}</span>
          <span className={`status-pill pill-${isRunning ? "live" : p.tone}`}>
            {isRunning ? "作答中" : p.text}
          </span>
        </div>
        <p className="activity-sub">
          <span>{s.name_two !== "" ? s.name_two : "问卷"}</span>
          <span>{clock(s.start_time)}</span>
        </p>
        {state?.error !== undefined && state?.error !== null && (
          <p className="ai-err">状态判定失败：{state.error}</p>
        )}
        {fail !== undefined && <p className="ai-err">{fail}</p>}
        {queueText !== null && <p className="activity-sub"><span>{queueText}</span></p>}
        {queue?.error !== undefined && queue?.error !== null && (
          <p className="ai-err">{queue.error}</p>
        )}
        {queue !== undefined && queue.skipped > 0 && (
          <p className="activity-sub">
            <span>
              有 {queue.skipped} 题手机端无法完成，未自动提交；请点悬浮窗的「交」提交。
            </span>
          </p>
        )}
        {!isAnswered(s) && !isEnded(s) && (
          <div className="activity-actions">
            {isRunning ? (
              <button className="btn-mini" onClick={() => void stop(s)}>
                停止（不提交）
              </button>
            ) : (
              <button
                className="btn-mini"
                disabled={polling}
                onClick={() => void answer(s)}
              >
                {fail !== undefined ? "重试" : "作答"}
              </button>
            )}
          </div>
        )}
      </div>
    );
  };

  return (
    <div className="page">
      <header className="page-head">
        <button className="icon-btn" onClick={onBack} aria-label="返回课程">
          ‹
        </button>
        <div className="detail-title">
          <h1 className="logo logo-sm">问卷</h1>
          <p className="tagline">{courseName}</p>
        </div>
      </header>

      <div className="fetch-bar">
        <span className={`live-dot ${busy ? "is-scanning" : "is-idle"}`} />
        <span className="fetch-text">
          {busy
            ? "正在逐份判定状态…"
            : checkedAt === null
              ? `共 ${surveys.length} 份 · 状态待判定`
              : `已判定 ${judged}/${surveys.length} · ${clock(checkedAt)}`}
        </span>
        <button className="btn-mini" disabled={busy} onClick={() => void refresh()}>
          {busy ? "判定中…" : "刷新状态"}
        </button>
      </div>

      {error !== null && (
        <div className="banner banner-error">
          <span>{error}</span>
          <button className="link" onClick={() => setError(null)}>
            知道了
          </button>
        </div>
      )}

      {msg !== null && (
        <div className={msg.ok ? "banner banner-ok" : "banner banner-error"}>
          <span>{msg.text}</span>
          <button className="link" onClick={() => setMsg(null)}>
            知道了
          </button>
        </div>
      )}

      {surveys.length === 0 && (
        <div className="empty">
          <p className="big-dot">◎</p>
          <p>这门课没有问卷</p>
        </div>
      )}

      {pending.length > 0 && (
        <>
          <div className="sec-head">
            <h2 className="section-title">
              待处理<span className="sec-num">{pending.length}</span>
            </h2>
            <span className="sec-side">提交不可撤销</span>
          </div>
          <div className="activity-panel">{pending.map(renderItem)}</div>
        </>
      )}

      {answered.length > 0 && (
        <>
          <div className="sec-head">
            <h2 className="section-title">
              已提交<span className="sec-num">{answered.length}</span>
            </h2>
            <span className="sec-side">云端判定</span>
          </div>
          <div className="activity-panel">{answered.map(renderItem)}</div>
        </>
      )}

      {ended.length > 0 && (
        <>
          <div className="sec-head">
            <h2 className="section-title">
              已结束<span className="sec-num">{ended.length}</span>
            </h2>
            <span className="sec-side">只读</span>
          </div>
          <div className="activity-panel">{ended.map(renderItem)}</div>
        </>
      )}
    </div>
  );
}

/** 时间戳 → hh:mm */
function clock(ts: number): string {
  const d = new Date(ts);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}
