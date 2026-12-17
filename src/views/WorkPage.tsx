import { useEffect, useState } from "react";
import type { Course, WorkCard, WorkQueueSnapshot } from "../types";
import { getWorkQueue, scanCourseWorks, startWorkQueue, stopWorkQueue } from "../api";
import { confirmDialog } from "../dialog";
import { pushBackHandler } from "../backNav";

interface Props {
  uid: string;
  course: Course;
  onBack: () => void;
}

type Tone = "live" | "ok" | "warn" | "end";

/**
 * 还需要作答的作业。
 *
 * 「未交」是没提交过；「待重做」是老师退回/允许重做，服务端同样会下发
 * 可作答的封面页（按钮走 `redo()`）。两者都必须显示 AI 作答按钮，
 * 否则退回的作业在界面上直接消失。
 */
function isPending(card: WorkCard): boolean {
  return card.status.includes("未交") || card.status.includes("待重做");
}

function pillTone(card: WorkCard): Tone {
  if (isPending(card)) return "warn";
  if (card.status.includes("待批阅")) return "live";
  return "ok";
}

/**
 * 作业 / 考试页
 *
 * 进入本页 **不发请求**：只有点「扫描作业」才走 work/task-list。
 * 作答交给 `:core` 的作业队列执行，划掉应用也不会中断。
 */
export default function WorkPage({ uid, course, onBack }: Props) {
  const [busy, setBusy] = useState(false);
  const [cards, setCards] = useState<WorkCard[] | null>(null);
  const [scannedAt, setScannedAt] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  /** 正在提交的 workId：同一时间只允许一份，提交不可撤销 */
  const [submitting, setSubmitting] = useState<string | null>(null);
  /** 队列快照：只在本次会话里跑过队列后才有 */
  const [queue, setQueue] = useState<WorkQueueSnapshot | null>(null);
  /** 是否轮询队列：队列跑完就停，不为一个静止的快照每秒发请求 */
  const [polling, setPolling] = useState(false);

  // 返回键：回到课程详情，课程详情的扫描结果保持不变
  useEffect(() => pushBackHandler(onBack), [onBack]);

  const scan = async () => {
    setBusy(true);
    setError(null);
    try {
      const list = await scanCourseWorks(uid, course);
      setCards(list);
      setScannedAt(Date.now());
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  // 队列快照：`:core` 每秒发布一次
  useEffect(() => {
    if (!polling) return;
    let alive = true;
    const tick = async () => {
      try {
        const snapshot = await getWorkQueue(uid, course);
        if (!alive) return;
        // null：core 那边已经没有这份队列（进程重启过），界面要跟着清空
        setQueue(snapshot);
        if (snapshot === null || !snapshot.running) setPolling(false);
      } catch {
        // 轮询失败不打扰用户，下一轮会重试
      }
    };
    void tick();
    const timer = window.setInterval(() => void tick(), 1000);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
    // course 的 id 不变就不重建轮询；对象本身由父组件固定持有
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [polling, uid, course.course_id, course.class_id]);

  /**
   * 发起 AI 作答
   *
   * 提交不可撤销，先 confirm；随后把队列交给 `:core`，这里只回显进度。
   */
  const submit = async (card: WorkCard) => {
    if (submitting !== null) return;
    const ok = await confirmDialog({
      title: "AI 作答提交",
      message: `将对「${card.title}」执行 AI 作答并提交，提交后不可撤销。`,
      confirmText: "继续",
    });
    if (!ok) return;
    setSubmitting(card.work_id);
    setError(null);
    try {
      const snapshot = await startWorkQueue(uid, course, [card]);
      setQueue(snapshot);
      setPolling(true);
    } catch (e) {
      setError(String(e));
    } finally {
      setSubmitting(null);
    }
  };

  /** 停止队列：worker 在题目之间收尾，已暂存的题保留 */
  const stop = async () => {
    try {
      setQueue(await stopWorkQueue(uid, course));
      setPolling(false);
    } catch (e) {
      setError(String(e));
    }
  };

  const list = cards ?? [];
  const pending = list.filter(isPending);
  const done = list.filter((c) => !isPending(c));

  const queueItem = (card: WorkCard) =>
    queue?.items.find((i) => i.work_id === card.work_id) ?? null;

  const renderCard = (card: WorkCard) => {
    const item = queueItem(card);
    const running = item?.status === "running" || item?.status === "pending";
    const label =
      item === null
        ? "AI 作答并提交"
        : item.status === "running"
          ? "作答中…"
          : item.status === "pending"
            ? "排队中…"
            : item.status === "done"
              ? "已提交"
              : item.status === "stopped"
                ? "已停止 · 重试"
                : "重试";
    return (
      <div className="activity-row" key={card.work_id}>
        <div className="activity-head">
          <span className="event-title">{card.title}</span>
          <span className="activity-tags">
            {item !== null && (
              <span className={`status-pill pill-${item.status === "done" ? "ok" : item.status === "running" ? "live" : "end"}`}>
                {item.questions > 0 ? `已答 ${item.answered}/${item.questions} 题` : "取题中"}
              </span>
            )}
            <span className={`status-pill pill-${pillTone(card)}`}>{card.status}</span>
          </span>
        </div>
        <p className="activity-sub">
          <span>{card.deadline !== "" ? card.deadline : "无截止时间"}</span>
        </p>
        {item !== null && item.error !== null && <p className="ai-err">{item.error}</p>}
        {isPending(card) && (
          <div className="activity-actions">
            {item?.status === "running" && (
              <button className="btn-mini" onClick={() => void stop()}>
                停止
              </button>
            )}
            <button
              className="btn-mini"
              disabled={submitting !== null || running || card.url === ""}
              onClick={() => void submit(card)}
            >
              {card.url === "" ? "未适配" : submitting === card.work_id ? "提交中…" : label}
            </button>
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
          <h1 className="logo logo-sm">作业 / 考试</h1>
          <p className="tagline">{course.name}</p>
        </div>
      </header>

      <div className="fetch-bar">
        <span className={`live-dot ${busy ? "is-scanning" : "is-idle"}`} />
        <span className="fetch-text">
          {busy
            ? "正在扫描作业…"
            : scannedAt === null
              ? "尚未扫描：点右侧按钮读取这门课的作业"
              : `上次扫描 ${clock(scannedAt)} · ${list.length} 项`}
        </span>
        <button className="btn-mini" disabled={busy} onClick={() => void scan()}>
          {busy ? "扫描中…" : "扫描作业"}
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

      {!busy && cards === null && (
        <div className="empty">
          <p className="big-dot">◎</p>
          <p>点「扫描作业」读取作业列表与云端状态</p>
        </div>
      )}

      {!busy && cards !== null && list.length === 0 && (
        <div className="empty">
          <p className="big-dot">◎</p>
          <p>这门课没有作业 / 考试</p>
        </div>
      )}

      {pending.length > 0 && (
        <>
          <div className="sec-head">
            <h2 className="section-title">
              待作答<span className="sec-num">{pending.length}</span>
            </h2>
            <span className="sec-side">提交不可撤销</span>
          </div>
          <div className="activity-panel">{pending.map(renderCard)}</div>
        </>
      )}

      {done.length > 0 && (
        <>
          <div className="sec-head">
            <h2 className="section-title">
              已交 · 待批阅<span className="sec-num">{done.length}</span>
            </h2>
            <span className="sec-side">服务端状态</span>
          </div>
          <div className="activity-panel">{done.map(renderCard)}</div>
        </>
      )}

      {queue !== null && (
        <div className="ops">
          <div className="ops-head">
            <span className="ops-title">作答队列</span>
            <span className="ops-chip">
              {queue.running
                ? `进行中 ${(queue.current_index ?? 0) + 1}/${queue.items.length}`
                : "已结束"}
            </span>
          </div>
          {queue.ai_model !== "" && (
            <p className="ops-tip ops-tip-top">模型：{queue.ai_model}</p>
          )}
          {queue.error !== null && <p className="ai-err">{queue.error}</p>}
          {queue.skipped > 0 && (
            <p className="ops-tip">有 {queue.skipped} 题手机端无法完成，未自动交卷；请点悬浮窗的「交」提交。</p>
          )}
          {queue.running && (
            <div className="ops-row">
              <div className="ops-main">
                <div className="ops-sub">跑在 core 进程里，划掉应用也不会中断</div>
              </div>
              <button className="mini" onClick={() => void stop()}>
                停止
              </button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}

/** 时间戳 → hh:mm */
function clock(ts: number): string {
  const d = new Date(ts);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}
