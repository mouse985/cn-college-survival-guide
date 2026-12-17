import { useEffect, useMemo, useState, type CSSProperties } from "react";
import { getItem, setItem } from "../qqstore";
import type {
  AccountInfo,
  RenCaiYaStudyCourse,
  RenCaiYaStudyDetail,
  RenCaiYaStudyQueueSnapshot,
} from "../types";
import {
  getRenCaiYaStudyDetail,
  getRenCaiYaStudyQueue,
  openStudyOverlaySettings,
  scanRenCaiYaStudyCourses,
  startRenCaiYaStudyQueue,
  stopRenCaiYaStudyQueue,
  studyOverlayStatus,
} from "../api";

interface Props {
  /** 从账号卡片进入的当前用户；本页所有操作都只作用于这个账号 */
  account: AccountInfo;
}

function fmtDuration(secs: number): string {
  if (secs <= 0) return "--";
  const m = Math.floor(secs / 60);
  const s = secs % 60;
  return `${m}:${String(s).padStart(2, "0")}`;
}

function itemStatusText(status: string): string {
  if (status === "running") return "进行中";
  if (status === "done") return "已完成";
  if (status === "failed") return "失败";
  return "待刷";
}

/** 倍速本地记住；后端只接受这三个值 */
const SPEED_KEY = "qingqian.rencaiya-study-speed";

function loadSpeed(): number {
  const raw = Number(getItem(SPEED_KEY));
  return raw === 1.5 || raw === 2 ? raw : 1;
}

/** 悬浮窗授权只在 Android 上存在 */
const IS_ANDROID = navigator.userAgent.includes("Android");

/**
 * 人才呀刷课
 *
 * 页面绑定「从账号卡片进入的那个用户」：账号由 App 传入，页面内不再提供切换。
 * 要换账号，返回账号卡片页点另一张卡片即可——这样扫描、队列、轮询都只有一个 uid，
 * 不会出现「页面显示 A、队列跑在 B」的混乱。
 *
 * 结构与学习通刷课页一致：顶部控制台（进度环 / 开始停止 / 重新扫描 / 倍速 / 后台保活），
 * 下面是章节清单；队列活在 `:core`，划掉应用仍会继续。
 */
export default function RenCaiYaStudy({ account }: Props) {
  const uid = account.uid;

  const [courses, setCourses] = useState<RenCaiYaStudyCourse[] | null>(null);
  const [selected, setSelected] = useState<RenCaiYaStudyCourse | null>(null);
  const [detail, setDetail] = useState<RenCaiYaStudyDetail | null>(null);
  const [queue, setQueue] = useState<RenCaiYaStudyQueueSnapshot | null>(null);
  const [scanning, setScanning] = useState(false);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** 播放倍速：只在建队列时生效 */
  const [speed, setSpeed] = useState<number>(loadSpeed);
  /** 系统悬浮窗授权；null = 还没查过 */
  const [overlayGranted, setOverlayGranted] = useState<boolean | null>(null);

  const scan = async () => {
    setScanning(true);
    setError(null);
    try {
      setCourses(await scanRenCaiYaStudyCourses(uid));
    } catch (e) {
      setError(String(e));
      setCourses([]);
    } finally {
      setScanning(false);
    }
  };

  // uid 变了就是另一个账号：清空上一账号的所有页面状态，再重新扫描
  useEffect(() => {
    setSelected(null);
    setDetail(null);
    setQueue(null);
    setCourses(null);
    setError(null);
    void scan();
    // scan 依赖 uid，这里用 uid 作为唯一触发条件
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [uid]);

  /** 悬浮窗授权状态：从系统设置返回后自动刷新 */
  useEffect(() => {
    if (!IS_ANDROID) return;
    let alive = true;
    const refresh = () => {
      void studyOverlayStatus()
        .then((granted) => {
          if (alive) setOverlayGranted(granted);
        })
        .catch(() => {
          // 查不到就保持原状，不覆盖用户已看到的结论
        });
    };
    const onVisible = () => {
      if (document.visibilityState === "visible") refresh();
    };
    refresh();
    document.addEventListener("visibilitychange", onVisible);
    window.addEventListener("focus", refresh);
    return () => {
      alive = false;
      document.removeEventListener("visibilitychange", onVisible);
      window.removeEventListener("focus", refresh);
    };
  }, []);

  // 未授权时轮询：用户从设置页回来会自动转成已授权
  useEffect(() => {
    if (!IS_ANDROID || overlayGranted !== false) return;
    const timer = window.setInterval(() => {
      void studyOverlayStatus()
        .then((granted) => {
          if (granted) setOverlayGranted(true);
        })
        .catch(() => {
          // 下一轮重试
        });
    }, 1500);
    return () => window.clearInterval(timer);
  }, [overlayGranted]);

  // 进入课程后轮询队列：状态由 `:core` 每秒发布
  useEffect(() => {
    if (selected === null) return;
    let alive = true;
    const tick = async () => {
      try {
        const q = await getRenCaiYaStudyQueue(uid, selected.sop_course_id);
        if (alive) setQueue(q);
      } catch {
        // 轮询失败不打扰用户，下一轮重试
      }
    };
    void tick();
    const timer = window.setInterval(() => void tick(), 1500);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, [uid, selected]);

  const openCourse = async (course: RenCaiYaStudyCourse) => {
    setSelected(course);
    setError(null);
    setLoadingDetail(true);
    try {
      const [d, q] = await Promise.all([
        getRenCaiYaStudyDetail(uid, course.sop_course_id),
        getRenCaiYaStudyQueue(uid, course.sop_course_id),
      ]);
      setDetail(d);
      setQueue(q);
    } catch (e) {
      setError(String(e));
    } finally {
      setLoadingDetail(false);
    }
  };

  /** 重新拉章节清单：只读接口，不会丢已上报的进度 */
  const rescanDetail = async () => {
    if (selected === null) return;
    setBusy(true);
    setError(null);
    try {
      const [d, q] = await Promise.all([
        getRenCaiYaStudyDetail(uid, selected.sop_course_id),
        getRenCaiYaStudyQueue(uid, selected.sop_course_id),
      ]);
      setDetail(d);
      setQueue(q);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const start = async () => {
    if (selected === null) return;
    setBusy(true);
    setError(null);
    try {
      if (IS_ANDROID) {
        const granted = await studyOverlayStatus();
        setOverlayGranted(granted);
        if (!granted) {
          await openStudyOverlaySettings();
          setError("已打开「显示在其他应用上层」授权页，开启权限后回来再点一次一键刷课");
          return;
        }
      }
      const q = await startRenCaiYaStudyQueue(
        uid,
        selected.sop_course_id,
        detail?.course_name ?? selected.sop_course_name,
        speed,
      );
      setQueue(q);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const stop = async () => {
    if (selected === null) return;
    setBusy(true);
    try {
      const q = await stopRenCaiYaStudyQueue(uid, selected.sop_course_id);
      setQueue(q);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const grantOverlay = async () => {
    try {
      await openStudyOverlaySettings();
    } catch (e) {
      setError(String(e));
    }
  };

  const pickSpeed = (next: number) => {
    if (queueRunning) return;
    setSpeed(next);
    setItem(SPEED_KEY, String(next));
  };

  /** 返回课程列表；换账号请再返回账号卡片页选另一张卡片 */
  const back = () => {
    setSelected(null);
    setDetail(null);
    setQueue(null);
    void scan();
  };

  const pendingChapters = detail?.chapters.filter((c) => c.progress < 98) ?? [];
  const queueByChapter = useMemo(() => {
    const map = new Map<number, NonNullable<RenCaiYaStudyQueueSnapshot["items"]>[number]>();
    if (queue !== null) {
      for (const item of queue.items) map.set(item.chapter_id, item);
    }
    return map;
  }, [queue]);

  const queueRunning = queue !== null && queue.running;
  const totalCount = queue?.total ?? detail?.chapters.length ?? 0;
  const doneCount =
    queue?.done ?? detail?.chapters.filter((c) => c.progress >= 98).length ?? 0;
  const overallPct = totalCount === 0 ? 0 : Math.round((doneCount / totalCount) * 100);

  const heroTitle = queueRunning
    ? "自动刷课中"
    : queue === null
      ? "准备就绪"
      : queue.status === "done"
        ? "本门课已刷完"
        : queue.status === "stopped"
          ? "已暂停"
          : queue.status === "failed"
            ? "刷课失败"
            : "准备就绪";

  const heroSub = queueRunning
    ? `${queue?.current ?? "正在准备下一节"} · ${doneCount}/${totalCount} 节`
    : totalCount === 0
      ? "这门课没有需要刷的视频章节"
      : pendingChapters.length > 0
        ? `待刷 ${pendingChapters.length} 节，共 ${totalCount} 节，点「一键刷课」开始`
        : `共 ${totalCount} 节，章节都已刷完`;

  return (
    <div className="page pad">
      <div className="qx-hd">
        <div className="qx-hd-main">
          <p className="qx-hd-kicker">
            人才呀 · {account.name ?? account.uid}（{uid}）
          </p>
          <h1 className="qx-hd-title">刷课</h1>
          <p className="qx-hd-sub">
            {selected === null
              ? "先扫描当前账号需要刷的视频课，再点课程查看章节清单；要换账号请返回账号卡片页。"
              : `${selected.sop_course_name} · 当前账号 ${account.name ?? uid}`}
          </p>
        </div>
        {selected === null ? (
          <button className="qx-mini-btn" disabled={scanning} onClick={() => void scan()}>
            {scanning ? "扫描中…" : "重新扫描"}
          </button>
        ) : (
          <button className="qx-mini-btn" onClick={back}>
            返回课程
          </button>
        )}
      </div>

      {error !== null && <div className="banner banner-error">{error}</div>}

      {selected === null && scanning && courses === null && (
        <div className="empty">
          <div className="spinner" />
          <p>正在扫描课程与视频进度…</p>
        </div>
      )}

      {selected === null && courses !== null && courses.length === 0 && !scanning && (
        <div className="empty">
          <p className="big-dot">✓</p>
          <p>这个账号没有需要刷的视频课</p>
        </div>
      )}

      {selected === null && courses !== null && courses.length > 0 && (
        <div className="rstudy-list">
          {courses.map((c) => (
            <button
              key={`${c.ims_course_id}-${c.sop_course_id}`}
              className="qx-row"
              onClick={() => void openCourse(c)}
            >
              <span className="qx-row-stripe" />
              <div className="qx-row-body">
                <p className="qx-row-title">{c.sop_course_name}</p>
                <p className="qx-row-meta">
                  进度 {c.progress}% · 待刷 {c.pending_count} 节 · {c.ims_course_name}
                </p>
                <div className="rstudy-bar">
                  <span style={{ width: `${Math.max(0, Math.min(100, c.progress))}%` }} />
                </div>
              </div>
              <span className="qx-row-chev">›</span>
            </button>
          ))}
        </div>
      )}

      {selected !== null && (
        <>
          {loadingDetail && detail === null && (
            <div className="empty">
              <div className="spinner" />
              <p>正在读取章节清单…</p>
            </div>
          )}

          {detail !== null && (
            <>
              {/* 控制台：与学习通刷课页同一套结构，便于对照调节 */}
              <section className={`pad-hero${queueRunning ? " is-live" : ""}`}>
                <div className="pad-rail">
                  <div className="pad-ring" style={{ "--pct": overallPct } as CSSProperties}>
                    <div className="pad-ring-inner">
                      <span className="pad-ring-num">
                        {overallPct}
                        <i>%</i>
                      </span>
                      <span className="pad-ring-cap">
                        {doneCount}/{totalCount}
                      </span>
                    </div>
                  </div>

                  <div className="pad-rail-actions">
                    {queueRunning ? (
                      <button
                        className="btn-primary pad-btn"
                        disabled={busy}
                        onClick={() => void stop()}
                      >
                        {busy ? "停止中…" : "停止刷课"}
                      </button>
                    ) : (
                      <button
                        className="btn-primary pad-btn"
                        disabled={busy || pendingChapters.length === 0}
                        onClick={() => void start()}
                      >
                        {busy
                          ? "启动中…"
                          : queue !== null && queue.done > 0
                            ? "继续刷课"
                            : "一键刷课"}
                      </button>
                    )}
                    <button
                      className="btn-ghost pad-btn"
                      disabled={busy || queueRunning}
                      onClick={() => void rescanDetail()}
                    >
                      重新扫描
                    </button>
                  </div>
                </div>

                <div className="pad-hero-main">
                  <p className="pad-hero-title">
                    {queueRunning && <span className="pad-pulse" aria-hidden="true" />}
                    {heroTitle}
                  </p>
                  <p className="pad-hero-sub">{heroSub}</p>
                  <div className="pad-channel">
                    <span className="pad-channel-label">上报接口</span>
                    <span className="chip chip-ok">旧版学院 API</span>
                    <span className="pad-channel-note">
                      使用当前账号已保存的 token，按真实观看时间逐节上报
                    </span>
                  </div>
                  <div className="pad-channel">
                    <span className="pad-channel-label">播放倍速</span>
                    <div className="pad-seg" role="radiogroup" aria-label="播放倍速">
                      {[1, 1.5, 2].map((value) => (
                        <button
                          key={value}
                          type="button"
                          role="radio"
                          aria-checked={speed === value}
                          className={`pad-seg-item${speed === value ? " is-on" : ""}`}
                          disabled={queueRunning || busy}
                          onClick={() => pickSpeed(value)}
                        >
                          {value}x
                        </button>
                      ))}
                    </div>
                    <span className="pad-channel-note">
                      {queueRunning
                        ? `本队列按 ${queue?.speed ?? speed}x 上报，要改倍速请先停止`
                        : speed === 1
                          ? "心跳间隔不变，按真实流逝时间推进——最稳"
                          : `进度按 ${speed} 倍真实时间上报；服务端只认「增量 ≤ 真实流逝」时，可能整段不落库`}
                    </span>
                  </div>
                  {IS_ANDROID && overlayGranted !== null && (
                    <div className="pad-channel">
                      <span className="pad-channel-label">后台保活</span>
                      <span
                        className={overlayGranted ? "chip chip-ok" : "chip chip-warn"}
                      >
                        {overlayGranted ? "悬浮窗已授权" : "悬浮窗未授权"}
                      </span>
                      {!overlayGranted && (
                        <button className="link" onClick={() => void grantOverlay()}>
                          去授权
                        </button>
                      )}
                      <span className="pad-channel-note">
                        刷课期间由系统悬浮窗常驻前台：划掉最近任务、息屏都不会中断，悬浮窗上可直接停止
                      </span>
                    </div>
                  )}
                </div>
              </section>

              {queue !== null && (queue.current !== null || queue.error !== null) && (
                <div className="rstudy-queue">
                  {queue.current !== null && (
                    <p className="rstudy-current">正在刷：{queue.current}</p>
                  )}
                  {queue.error !== null && <p className="rstudy-error">{queue.error}</p>}
                </div>
              )}

              <div className="rstudy-list">
                {detail.chapters.map((ch) => {
                  const item = queueByChapter.get(ch.chapter_id);
                  const status = item?.status ?? (ch.progress >= 98 ? "done" : "pending");
                  return (
                    <div className="rstudy-item" key={ch.chapter_id}>
                      <div className="rstudy-item-body">
                        <p className="rstudy-item-title">{ch.chapter_name}</p>
                        <p className="rstudy-item-meta">
                          {ch.parent_name} · {fmtDuration(ch.duration_secs)}
                        </p>
                        <div className="rstudy-bar">
                          <span
                            style={{
                              width: `${Math.max(0, Math.min(100, item?.progress ?? ch.progress))}%`,
                            }}
                          />
                        </div>
                      </div>
                      <span className={`rstudy-pill is-${status}`}>{itemStatusText(status)}</span>
                    </div>
                  );
                })}
              </div>
            </>
          )}
        </>
      )}
    </div>
  );
}
