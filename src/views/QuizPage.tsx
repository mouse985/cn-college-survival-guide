import { useEffect, useState } from "react";
import type {
  Activity,
  Course,
  QuizPreview,
  QuizQueueSnapshot,
  QuizStatusView,
} from "../types";
import {
  getQuizQueue,
  previewQuiz,
  quizStatus,
  startQuizQueue,
  stopQuizQueue,
} from "../api";
import { confirmDialog } from "../dialog";
import { pushBackHandler } from "../backNav";

interface Props {
  uid: string;
  course: Course;
  activities: Activity[];
  onBack: () => void;
}

const STAGE_LABEL: Record<string, string> = {
  fetching: "读取题目",
  status: "检查活动",
  question: "AI 作答",
  answered: "已作答",
  submitting: "提交中",
  done: "完成",
};

const KIND_LABEL: Record<string, string> = {
  single: "单选",
  multiple: "多选",
  judge: "判断",
  blank: "填空",
  short: "简答",
  essay: "论述",
};

/**
 * 随堂练习
 *
 * 与作业/考试同一条 AI 作答链路：取题 → 逐题问模型 → 自动提交。
 * 页面只负责选择哪一道练习、展示进度与结果；真正的取题、作答、交卷在 Rust 侧。
 * 停止后本轮答案不会提交，避免交半份卷。
 */
export default function QuizPage({ uid, course, activities, onBack }: Props) {
  /** 当前/最近一次作答的 activeId */
  const [active, setActive] = useState<number | null>(null);
  /** activeId → `:core` 发布的最新快照 */
  const [queues, setQueues] = useState<Record<number, QuizQueueSnapshot>>({});
  const [polling, setPolling] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [stopping, setStopping] = useState(false);
  const [statuses, setStatuses] = useState<Record<number, QuizStatusView>>({});
  const [syncing, setSyncing] = useState(false);
  const [statusError, setStatusError] = useState<string | null>(null);
  /** 手动获取到的题目：activeId → 只读题目视图 */
  const [previews, setPreviews] = useState<Record<number, QuizPreview>>({});
  const [previewing, setPreviewing] = useState<number | null>(null);

  const snapshot = active !== null ? queues[active] : undefined;
  const running = snapshot?.running === true;

  useEffect(() => pushBackHandler(onBack), [onBack]);

  // 进入页面同步一次「本人是否已提交」：活动列表的 status 只说明老师是否结束，
  // 不区分本人有没有交过；已提交的练习必须从答题页的 studentAnswer 判断。
  const activityKey = activities.map((a) => `${a.id}:${a.url}`).join(",");
  useEffect(() => {
    if (activities.length === 0) return;
    let alive = true;
    setSyncing(true);
    setStatusError(null);
    quizStatus(
      uid,
      course.class_id,
      activities.map((a) => ({ activeId: a.id, url: a.url })),
    )
      .then((list) => {
        if (!alive) return;
        setStatuses((prev) => {
          const next = { ...prev };
          for (const item of list) next[item.activeId] = item;
          return next;
        });
        const failed = list.find((item) => item.error !== null);
        if (failed?.error) setStatusError(`部分练习状态读取失败：${failed.error}`);
      })
      .catch((e) => {
        if (alive) setStatusError(`提交状态同步失败：${String(e)}`);
      })
      .finally(() => {
        if (alive) setSyncing(false);
      });
    return () => {
      alive = false;
    };
    // activityKey 覆盖活动列表；uid/course 变化也要重查
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [uid, course.class_id, activityKey]);

  // `:core` 每秒发布一次快照，这里只在队列未结束时轮询
  useEffect(() => {
    if (!polling || active === null) return;
    let alive = true;
    const tick = async () => {
      try {
        const next = await getQuizQueue(
          uid,
          course.course_id,
          course.class_id,
          active,
        );
        if (!alive) return;
        if (next === null) {
          setPolling(false);
          setError("核心进程已重启，本轮作答进度已丢失");
          return;
        }
        setQueues((prev) => ({ ...prev, [active]: next }));
        if (next.submitted || next.already) {
          setStatuses((prev) => ({
            ...prev,
            [active]: {
              activeId: active,
              submitted: true,
              total: next.total,
              error: null,
            },
          }));
        }
        if (next.finished) setPolling(false);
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
    // course 的 id 不变就不重建轮询
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [polling, active, uid, course.course_id, course.class_id]);

  const start = async (act: Activity) => {
    if (polling) return;
    const ok = await confirmDialog({
      title: "AI 作答提交",
      message: `将对「${act.name_one || "随堂练习"}」执行 AI 作答并提交，提交后不可撤销。`,
      confirmText: "继续",
    });
    if (!ok) {
      return;
    }
    setActive(act.id);
    setError(null);
    setStopping(false);
    try {
      const next = await startQuizQueue(
        uid,
        course.course_id,
        course.class_id,
        act.id,
        act.url,
        course.name,
      );
      setQueues((prev) => ({ ...prev, [act.id]: next }));
      setPolling(true);
    } catch (e) {
      setError(String(e));
    }
  };

  const stop = async () => {
    if (active === null || !running || stopping) return;
    setStopping(true);
    try {
      const next = await stopQuizQueue(
        uid,
        course.course_id,
        course.class_id,
        active,
      );
      if (next !== null) {
        setQueues((prev) => ({ ...prev, [active]: next }));
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setStopping(false);
    }
  };

  /**
   * 手动获取题目：只读页面并解析，不调用模型、不提交。
   * 已提交的练习页面不再下发题目，这里同步把状态标成已提交。
   */
  const loadPreview = async (act: Activity) => {
    if (previewing !== null || running) return;
    setPreviewing(act.id);
    setError(null);
    try {
      const preview = await previewQuiz(uid, course.class_id, act.id, act.url);
      setPreviews((prev) => ({ ...prev, [act.id]: preview }));
      if (preview.answered) {
        setStatuses((prev) => ({
          ...prev,
          [act.id]: {
            activeId: act.id,
            submitted: true,
            total: preview.total,
            error: null,
          },
        }));
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setPreviewing(null);
    }
  };

  const live = activities.filter((a) => a.status === 1);
  const ended = activities.filter((a) => a.status !== 1);

  const renderItem = (act: Activity) => {
    const isLive = act.status === 1;
    const isRunning = running && active === act.id;
    const status = statuses[act.id];
    const submitted = status?.submitted === true;
    const tone = submitted ? "ok" : isRunning ? "ok" : isLive ? "live" : "end";
    return (
      <div
        className="activity-row"
        key={act.id}
        style={isLive && !submitted ? undefined : { opacity: 0.68 }}
      >
        <div className="activity-head">
          <span className="event-title">{act.name_one || act.name_two || "随堂练习"}</span>
          <span className={`status-pill pill-${tone}`}>
            {submitted ? "已提交" : isRunning ? "作答中" : isLive ? "进行中" : "已结束"}
          </span>
        </div>
        <p className="activity-sub">
          <span>{act.name_two !== "" ? act.name_two : "课堂练习"}</span>
          <span>{clock(act.start_time)}</span>
        </p>
        {submitted && (
          <p className="activity-sub">
            <span>已提交{status.total > 0 ? ` · ${status.total} 题` : ""}</span>
          </p>
        )}

        <div className="activity-actions">
          <button
            className="btn-mini"
            disabled={previewing !== null || running}
            onClick={() => void loadPreview(act)}
          >
            {previewing === act.id ? "取题中…" : "获取题目"}
          </button>
        </div>

        {previews[act.id] !== undefined && (
          <div className="activity-panel" style={{ marginTop: 10 }}>
            {previews[act.id].answered ? (
              <p className="activity-sub">
                <span>本人已提交，页面不再下发题目</span>
              </p>
            ) : previews[act.id].questions.length === 0 ? (
              <p className="activity-sub">
                <span>没有解析到题目</span>
              </p>
            ) : (
              previews[act.id].questions.map((q) => (
                <div className="activity-row" key={q.index}>
                  <div className="activity-head">
                    <span className="event-title">
                      {q.index + 1}. {q.stem}
                    </span>
                    <span className="status-pill pill-live">
                      {KIND_LABEL[q.kind] ?? q.kind}
                    </span>
                  </div>
                  {q.options.map((option, optionIndex) => (
                    <p className="activity-sub" key={optionIndex}>
                      <span>{option}</span>
                    </p>
                  ))}
                  {q.kind === "blank" && (
                    <p className="activity-sub">
                      <span>共 {q.blanks} 空</span>
                    </p>
                  )}
                </div>
              ))
            )}
          </div>
        )}

        {isLive && !submitted && (
          <button
            className="btn-block"
            disabled={running}
            onClick={() => void start(act)}
          >
            {isRunning ? "正在 AI 作答…" : "AI 作答并提交"}
          </button>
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
          <h1 className="logo logo-sm">随堂练习</h1>
          <p className="tagline">{course.name}</p>
        </div>
      </header>

      <div className="banner banner-note">
        AI 会读取题目后逐题作答并自动提交；提交不可撤销。停止后本轮答案不会上传。
      </div>

      <div className="fetch-bar">
        <span className={`live-dot ${syncing ? "is-live" : "is-idle"}`} />
        <span className="fetch-text">
          {syncing ? "正在同步提交状态…" : "提交状态已同步"}
        </span>
      </div>

      {statusError !== null && (
        <div className="banner banner-warn">
          <span>{statusError}</span>
          <button className="link" onClick={() => setStatusError(null)}>
            知道了
          </button>
        </div>
      )}

      {error !== null && (
        <div className="banner banner-error">
          <span>{error}</span>
          <button className="link" onClick={() => setError(null)}>
            知道了
          </button>
        </div>
      )}

      {snapshot !== undefined && (
        <div className="ops">
          <div className="ops-head">
            <span className="ops-title">
              {snapshot.running
                ? STAGE_LABEL[snapshot.stage] ?? snapshot.stage
                : snapshot.already
                  ? "之前已提交"
                  : snapshot.submitted
                    ? "已提交"
                    : "未提交"}
            </span>
            <span className={`ops-chip${snapshot.submitted ? "" : " warn"}`}>
              {snapshot.answered}/{snapshot.total} 题
            </span>
          </div>
          <div className="ops-row">
            <div className="ops-main">
              <div className="ops-name">
                {snapshot.running
                  ? `${snapshot.answered}/${snapshot.total} 题`
                  : snapshot.message}
              </div>
              <div className="ops-sub">{snapshot.message}</div>
            </div>
          </div>
          {snapshot.error !== null && (
            <div className="banner banner-error">
              <span>{snapshot.error}</span>
            </div>
          )}
          {snapshot.skipped > 0 && (
            <p className="ops-tip">
              有 {snapshot.skipped} 题手机端无法完成，未自动提交；请点悬浮窗的「交」提交。
            </p>
          )}
          {snapshot.answers.length > 0 && (
            <div className="activity-panel">
              {snapshot.answers.map((answer) => (
                <div className="activity-row" key={answer.index}>
                  <div className="activity-head">
                    <span className="event-title">
                      {answer.index + 1}. {answer.stem}
                    </span>
                    <span className="status-pill pill-live">
                      {KIND_LABEL[answer.kind] ?? answer.kind}
                    </span>
                  </div>
                  <p className="activity-sub">
                    <span>AI 答案：{answer.answer}</span>
                  </p>
                </div>
              ))}
            </div>
          )}
          {snapshot.running && (
            <button className="btn-block" disabled={stopping} onClick={() => void stop()}>
              {stopping ? "正在停止…" : "停止（不提交）"}
            </button>
          )}
        </div>
      )}

      {activities.length === 0 && (
        <div className="empty">
          <p className="big-dot">◎</p>
          <p>这门课没有随堂练习</p>
        </div>
      )}

      {live.length > 0 && (
        <>
          <div className="sec-head">
            <h2 className="section-title">
              进行中<span className="sec-num">{live.length}</span>
            </h2>
            <span className="sec-side">可 AI 作答</span>
          </div>
          <div className="activity-panel">{live.map(renderItem)}</div>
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
