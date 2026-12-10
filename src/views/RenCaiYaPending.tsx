import { useEffect, useMemo, useState } from "react";
import type {
  AccountInfo,
  RenCaiYaHomework,
  RenCaiYaHomeworkQueueSnapshot,
} from "../types";
import {
  listRenCaiYaAccounts,
  listRenCaiYaHomeworkQueues,
  scanRenCaiYaPendingHomeworks,
  startRenCaiYaHomeworkQueue,
  stopRenCaiYaHomeworkQueue,
} from "../api";
import {
  canSolveHomework,
  listCachedHomeworks,
  removeCachedHomework,
  saveCourseHomeworks,
  type CachedCourse,
} from "../rencaiyaHomeworkCache";

const WORK_STATUS: Record<string, string> = {
  "1": "待完成",
  "2": "已完成",
  "3": "未完成",
  "4": "打回",
};

function statusLabel(workStatus: string): string {
  return WORK_STATUS[workStatus] ?? "未知";
}

function statusTone(workStatus: string): "ok" | "warn" | "end" {
  if (workStatus === "2") return "ok";
  if (workStatus === "3") return "end";
  return "warn";
}

/** 队列状态文案；null = 这条作业还没有跑过队列 */
function queueText(queue: RenCaiYaHomeworkQueueSnapshot | null): string | null {
  if (queue === null) return null;
  if (queue.status === "done") return "已提交";
  if (queue.status === "failed") return `失败：${queue.error ?? "未知原因"}`;
  if (queue.status === "stopped") return "已停止（未提交）";
  // 交文件的作业没有题目数，进度就是阶段文案
  if (queue.running) return queue.stage || `已答 ${queue.answered}/${queue.total || "?"} 题`;
  return null;
}

/**
 * 人才呀 · 未完成作业汇总
 *
 * 数据全部来自本地缓存：课程页每次拉到作业列表都会写入（见 rencaiyaHomeworkCache），
 * 这里只读不请求，所以打开这一页不会产生任何课程扫描。
 *
 * 只展示「可作答」的作业：待完成/打回，以及截止前可重交的已完成主观作业
 * （客观卷交过就不再列出）；判定口径与课程页、后端 is_pending_solvable 一致；
 * 作答仍走原来的作业 AI 队列（跑在 `:core`），提交成功后自动从汇总里移除。
 */
export default function RenCaiYaPending() {
  // 账号列表是本地读取（不联网、不扫课），用来确定用哪个账号的缓存
  const [accounts, setAccounts] = useState<AccountInfo[]>([]);
  const [accountsLoaded, setAccountsLoaded] = useState(false);
  const [courses, setCourses] = useState<CachedCourse[]>([]);
  const [queues, setQueues] = useState<RenCaiYaHomeworkQueueSnapshot[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [startingId, setStartingId] = useState<number | null>(null);
  const [scanning, setScanning] = useState(false);
  const [scannedAt, setScannedAt] = useState<number | null>(null);

  useEffect(() => {
    let alive = true;
    listRenCaiYaAccounts()
      .then((list) => {
        if (alive) setAccounts(list);
      })
      .catch((e) => {
        if (alive) setError(String(e));
      })
      .finally(() => {
        if (alive) setAccountsLoaded(true);
      });
    return () => {
      alive = false;
    };
  }, []);

  const uid = accounts.find((a) => a.error === null)?.uid ?? null;

  // 读本地缓存：不发任何网络请求
  useEffect(() => {
    setCourses(uid === null ? [] : listCachedHomeworks(uid));
  }, [uid]);

  // 队列快照：只为展示进度和判断哪些已经提交
  useEffect(() => {
    if (uid === null) return;
    let alive = true;
    const tick = async () => {
      try {
        const list = await listRenCaiYaHomeworkQueues();
        if (alive) setQueues(list.filter((q) => q.uid === uid));
      } catch {
        // 轮询失败不打扰用户，下一轮会重试
      }
    };
    void tick();
    const timer = window.setInterval(() => void tick(), 1500);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, [uid]);

  // 队列提交成功 = 作业已完成：从缓存里剔除，汇总列表自动少一条
  useEffect(() => {
    if (uid === null) return;
    let removed = false;
    for (const queue of queues) {
      if (queue.submitted || queue.status === "done") {
        if (removeCachedHomework(uid, queue.course_id, queue.activity_id)) {
          removed = true;
        }
      }
    }
    if (removed) setCourses(listCachedHomeworks(uid));
  }, [queues, uid]);

  const groups = useMemo(() => {
    const finished = new Set(
      queues
        .filter((q) => q.submitted || q.status === "done")
        .map((q) => `${q.course_id}:${q.activity_id}`),
    );
    return courses
      .map((course) => ({
        ...course,
        items: course.items.filter(
          (hw) =>
            canSolveHomework(hw) && !finished.has(`${course.courseId}:${hw.activity_id}`),
        ),
      }))
      .filter((group) => group.items.length > 0);
  }, [courses, queues]);

  const total = groups.reduce((sum, group) => sum + group.items.length, 0);

  const findQueue = (
    courseId: string,
    activityId: number,
  ): RenCaiYaHomeworkQueueSnapshot | null =>
    queues.find((q) => q.course_id === courseId && q.activity_id === activityId) ?? null;

  /**
   * 主动获取：后端逐门课串行拉取，前端只负责把结果按课程写回缓存。
   *
   * 这里不做任何并发或轮询：按钮一次只发一条命令，请求节奏由后端控制
   * （0.9~1.5 秒抖动 + 60 秒冷却），避免触发人机验证。
   */
  const refresh = async () => {
    if (uid === null || scanning) return;
    setScanning(true);
    setError(null);
    try {
      const result = await scanRenCaiYaPendingHomeworks(uid);
      // 空数组的课程也要写：覆盖旧缓存，避免已提交的作业继续挂在汇总里
      for (const course of result.courses) {
        saveCourseHomeworks(uid, course.course_id, course.course_name, course.items);
      }
      setCourses(listCachedHomeworks(uid));
      setScannedAt(result.scanned_at);
      if (result.failures.length > 0) {
        setError(`部分课程未获取成功：${result.failures.join("；")}`);
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setScanning(false);
    }
  };

  const startHomework = async (
    courseId: string,
    courseName: string,
    homework: RenCaiYaHomework,
  ) => {
    if (uid === null) return;
    const resubmit = homework.homework_style === "1" && homework.work_status === "2";
    const tip = resubmit
      ? `将对「${homework.name}」重新生成并提交，会覆盖上次提交。继续？`
      : `将对「${homework.name}」执行 AI 答题并提交，提交后不可修改。继续？`;
    if (!confirm(tip)) {
      return;
    }
    setError(null);
    setStartingId(homework.activity_id);
    try {
      const snapshot = await startRenCaiYaHomeworkQueue(
        uid,
        courseId,
        courseName,
        homework.activity_id,
      );
      setQueues((prev) => [
        snapshot,
        ...prev.filter((q) => q.activity_id !== snapshot.activity_id),
      ]);
    } catch (e) {
      setError(String(e));
    } finally {
      setStartingId(null);
    }
  };

  const stopHomework = async (queue: RenCaiYaHomeworkQueueSnapshot) => {
    if (uid === null) return;
    try {
      const next = await stopRenCaiYaHomeworkQueue(uid, queue.activity_id);
      if (next !== null) {
        setQueues((prev) =>
          prev.map((q) => (q.activity_id === next.activity_id ? next : q)),
        );
      }
    } catch (e) {
      setError(String(e));
    }
  };

  return (
    <div className="page">
      <header className="page-head">
        <div className="head-grow">
          <h1 className="logo logo-sm">未完成作业</h1>
          <p className="tagline">
            主动获取时逐门课串行请求 · 不并发
            {scannedAt !== null
              ? ` · 上次 ${new Date(scannedAt * 1000).toLocaleTimeString("zh-CN", {
                  hour12: false,
                })}`
              : ""}
          </p>
        </div>
        <span className="chip">{total} 个</span>
        <button
          className="btn-mini"
          disabled={scanning || uid === null}
          onClick={() => void refresh()}
        >
          {scanning ? "获取中…" : "主动获取"}
        </button>
      </header>

      {scanning && (
        <div className="banner banner-ok">
          <div className="spinner" />
          正在逐门拉取作业列表，约 1 秒一门课，请勿离开…
        </div>
      )}

      {error !== null && <div className="banner banner-error">{error}</div>}

      {!accountsLoaded && (
        <div className="empty">
          <div className="spinner" />
          <p>正在读取账号…</p>
        </div>
      )}

      {accountsLoaded && uid === null && (
        <div className="empty">
          <p className="big-dot">◎</p>
          <p>请先在人才呀平台登录账号</p>
        </div>
      )}

      {accountsLoaded && uid !== null && courses.length === 0 && (
        <div className="empty">
          <p className="big-dot">◎</p>
          <p>还没有获取过作业数据</p>
          <p className="hint">
            点击右上角「主动获取」，或进入人才呀课程页打开一次课程
          </p>
        </div>
      )}

      {accountsLoaded && uid !== null && courses.length > 0 && groups.length === 0 && (
        <div className="empty">
          <p className="big-dot">✓</p>
          <p>暂无可作答或可重交的作业</p>
        </div>
      )}

      {groups.map((group) => (
        <section className="platform-section" key={group.courseId}>
          <p className="section-label">{group.courseName}</p>
          <div className="activity-panel">
            {group.items.map((homework) => {
              const queue = findQueue(group.courseId, homework.activity_id);
              const running = queue?.running === true;
              const busy = startingId === homework.activity_id || running;
              const progress = queueText(queue);
              const label = running
                ? "答题中…"
                : queue?.status === "failed"
                  ? "重试"
                  : "AI 答题并提交";
              return (
                <div className="activity-row" key={homework.activity_id}>
                  <div className="activity-head">
                    <span className="event-title">{homework.name}</span>
                    <span className={`status-pill pill-${statusTone(homework.work_status)}`}>
                      {statusLabel(homework.work_status)}
                    </span>
                  </div>
                  <p className="activity-sub">
                    {homework.start_time} ~ {homework.end_time}
                  </p>
                  <p className="activity-sub">
                    {homework.homework_style === "1" ? "主观作业" : "客观作业"}
                    {progress !== null ? ` · ${progress}` : ""}
                  </p>
                  <div className="activity-actions">
                    {running && (
                      <button
                        className="btn-mini"
                        onClick={() => void stopHomework(queue)}
                      >
                        停止
                      </button>
                    )}
                    <button
                      className="btn-mini"
                      disabled={busy}
                      onClick={() =>
                        void startHomework(
                          group.courseId,
                          group.courseName,
                          homework,
                        )
                      }
                    >
                      {startingId === homework.activity_id ? "启动中…" : label}
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        </section>
      ))}
    </div>
  );
}
