import { useCallback, useEffect, useState } from "react";
import type { Course } from "../types";
import type { ExamTaskItem, ExamTasks } from "../api";
import { enterExam, listExamTasks } from "../api";
import { pushBackHandler } from "../backNav";

interface Props {
  uid: string;
  course: Course;
  onBack: () => void;
}

/** 直达结果：进了答题页 / 被门槛挡住 */
interface EnterState {
  url: string;
  busy: boolean;
  entered: boolean;
  need: string;
  note: string;
  questions: number;
  inner: string;
}

function toneOf(task: ExamTaskItem): string {
  if (task.status.includes("待做") || task.status.includes("未交")) return "live";
  if (task.status.includes("已交") || task.status.includes("已完成")) return "ok";
  return "end";
}

/**
 * 入口 7：考试直达
 *
 * 只做两件事：列出这门课的考试 → 把「继续考试」点掉，停在答题页。
 * 作答本身完全走入口 6（网页通用输入）：页内小圆点 → 通用识别 → AI 作答 → 回读核对。
 * 这里不写任何考试专用作答逻辑，所以试卷改版不会影响它。
 */
export default function ExamEntryPage({ uid, course, onBack }: Props) {
  const [busy, setBusy] = useState(false);
  const [list, setList] = useState<ExamTasks | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [entered, setEntered] = useState<EnterState | null>(null);
  // 直达是单窗口操作：同一时刻只能有一场在进，否则后一次会关掉前一次的窗口
  const [entering, setEntering] = useState<string | null>(null);

  useEffect(() => pushBackHandler(onBack), [onBack]);

  const scan = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      setList(await listExamTasks(uid, course));
    } catch (e) {
      setList(null);
      setError(String(e instanceof Error ? e.message : e));
    } finally {
      setBusy(false);
    }
  }, [uid, course]);

  useEffect(() => {
    void scan();
  }, [scan]);

  const enter = useCallback(
    async (task: ExamTaskItem) => {
      if (entering !== null) return;
      setEntering(task.url);
      setEntered({
        url: task.url,
        busy: true,
        entered: false,
        need: "",
        note: "",
        questions: 0,
        inner: "",
      });
      try {
        const r = await enterExam(uid, task.url);
        setEntered({
          url: task.url,
          busy: false,
          entered: r.entered,
          need: r.need,
          note: r.note,
          questions: r.questions,
          inner: r.inner,
        });
      } catch (e) {
        setEntered({
          url: task.url,
          busy: false,
          entered: false,
          need: "error",
          note: String(e instanceof Error ? e.message : e),
          questions: 0,
          inner: "",
        });
      } finally {
        setEntering(null);
      }
    },
    [uid, entering],
  );

  const items = list?.items ?? [];

  return (
    <div className="page">
      <header className="page-head">
        <button className="icon-btn" onClick={onBack} aria-label="返回课程">
          ‹
        </button>
        <div className="detail-title">
          <h1 className="logo logo-sm">考试直达</h1>
          <p className="tagline">{course.name}</p>
        </div>
      </header>

      <div className="fetch-bar">
        <span className={`live-dot ${busy ? "is-scanning" : "is-idle"}`} />
        <span className="fetch-text">
          {busy
            ? "正在读取这门课的考试…"
            : list === null
              ? "尚未读取：点右侧按钮列考试"
              : `共 ${items.length} 场考试`}
        </span>
        <button className="btn-mini" disabled={busy} onClick={() => void scan()}>
          {busy ? "读取中…" : "读取考试"}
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

      {!busy && list !== null && items.length === 0 && (
        <div className="empty">
          <p className="big-dot">◎</p>
          <p>这门课没有考试任务</p>
          <p className="hint">刚发布的考试要等一分钟才进列表，过会再点一次「读取考试」。</p>
        </div>
      )}

      {items.length > 0 && (
        <div className="activity-panel">
          {items.map((task) => {
            const state = entered !== null && entered.url === task.url ? entered : null;
            return (
              <div className="activity-row" key={task.taskrefId}>
                <div className="activity-head">
                  <span className="event-title">{task.title}</span>
                  <span className="activity-tags">
                    <span className={`status-pill pill-${toneOf(task)}`}>{task.status}</span>
                  </span>
                </div>
                <p className="activity-sub">
                  <span>{task.remain !== "" ? task.remain : "无剩余时间"}</span>
                  {!task.open && <span> · 未开放</span>}
                </p>
                <div className="activity-actions">
                  <button
                    className="btn-mini"
                    disabled={entering !== null}
                    onClick={() => void enter(task)}
                  >
                    {entering === task.url
                      ? "正在进入…"
                      : entering !== null
                        ? "另一场正在进入"
                        : "进入答题"}
                  </button>
                  <span className="hint">进去后点页内小圆点，走通用识别 + AI 作答</span>
                </div>

                {state !== null && !state.busy && (
                  <p className={state.entered ? "hint" : "ai-err"}>
                    {state.entered
                      ? state.questions > 0
                        ? `已进入答题页 · ${state.questions} 题 · ${state.note}`
                        : `已到考试页 · ${state.note}`
                      : `没有进入答题页 · ${state.note || "页面没有给出原因，可能还在加载，稍后再试"}`}
                    {state.need === "code" && "（把考试码填进页面再点继续，然后按小圆点）"}
                    {state.need === "face" && "（人脸要你在 App 里先认过）"}
                  </p>
                )}
              </div>
            );
          })}
        </div>
      )}

      {list !== null && list.sample !== "" && (
        <details className="activity-row">
          <summary className="hint">查看原始页面片段（排查用）</summary>
          <p className="activity-sub">{list.rawPath}</p>
          <pre style={{ whiteSpace: "pre-wrap", wordBreak: "break-all", fontSize: 12 }}>{list.sample}</pre>
        </details>
      )}
    </div>
  );
}
