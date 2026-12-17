import { useEffect, useState, type CSSProperties } from "react";
import { getItem, setItem } from "../qqstore";
import type {
  Course,
  QueueStatus,
  ReportChannel,
  StudyQueueItem,
  StudyQueueSnapshot,
  VideoScanSnapshot,
} from "../types";
import {
  collectFace,
  getStudyQueue,
  getVideoScan,
  openCaptcha,
  openStudyOverlaySettings,
  startStudyQueue,
  startVideoScan,
  stopStudyQueue,
  studyOverlayStatus,
} from "../api";
import FaceCaptureModal from "../components/FaceCaptureModal";

interface Props {
  uid: string;
  /** 学习通课程（博思没有视频任务点通道） */
  course: Course;
}

/** 需要人脸时只记章节：刷完队列后整队重启，不需要记住单张卡片 */
interface FaceTarget {
  chapterId: number;
  reason: string;
}

/** 秒 → h:mm:ss / m:ss */
function formatSec(total: number): string {
  const s = Math.max(0, Math.floor(total));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  const mm = h > 0 ? String(m).padStart(2, "0") : String(m);
  return `${h > 0 ? `${h}:` : ""}${mm}:${String(sec).padStart(2, "0")}`;
}

/** 倍速选择本地记住；后端只接受这三个值，其余一律按 1 倍 */
const SPEED_KEY = "qingqian.study-speed";

function loadSpeed(): number {
  const raw = Number(getItem(SPEED_KEY));
  return raw === 1.5 || raw === 2 ? raw : 1;
}

/** 悬浮窗授权只在 Android 上存在：桌面端没有「显示在其他应用上层」这个概念 */
const IS_ANDROID = navigator.userAgent.includes("Android");

/** 队列状态 → 界面文案 */
function statusLabel(status: QueueStatus): string {
  switch (status) {
    case "pending":
      return "排队中";
    case "running":
      return "上报中";
    case "resting":
      return "休息中";
    case "done":
      return "已完成";
    case "face_required":
      return "需人脸";
    case "failed":
      return "失败";
  }
}

/** 队列卡片的进度百分比（没有时长时按 0 处理） */
function itemPct(item: StudyQueueItem, shown: number): number {
  if (item.duration <= 0) return 0;
  return Math.min(100, Math.round((shown / item.duration) * 100));
}

/**
 * 播放头显示值
 *
 * 服务端只认「真实节奏」的心跳（60/120 秒一次），但真机播放器的进度条是每帧走的。
 * 这里按「最后一次上报」到当前时刻的秒差做插值，界面就每秒都在动，
 * 心跳回来后被真实值覆盖。
 *
 * 关键限制：只有那次上报还在信任窗口内（2×心跳间隔+10 秒）才插值。
 * 超出窗口说明上报已经停了，此时继续按墙钟推进就是在撒谎——
 * 界面上时间一直在走，服务端却一秒都没记。
 */
function shownProgress(
  item: StudyQueueItem,
  live: boolean,
  nowSec: number,
  speed: number,
): number {
  if (!live) return item.progress;
  const interval = item.report_interval || 60;
  if (item.last_beat_at <= 0 || nowSec - item.last_beat_at > 2 * interval + 10) {
    return item.progress;
  }
  const elapsed = Math.max(0, nowSec - item.last_beat_at);
  return Math.min(item.duration, item.progress + Math.floor(elapsed * speed));
}

/**
 * 课程详情 · 刷课
 *
 * 数据全在后端后台跑，这里只轮询展示：
 * 1. 任务点扫描（VideoScanSnapshot）：扫到一张显示一张，切页不中断；
 * 2. 代看队列（StudyQueueSnapshot）：一键刷课后按官方心跳节奏串行上报；
 * 3. 扫描途中新发现的任务点由后端直接追加到队尾，前端无需干预。
 */
export default function StudyPad({ uid, course }: Props) {
  const [snapshot, setSnapshot] = useState<VideoScanSnapshot | null>(null);
  const [queue, setQueue] = useState<StudyQueueSnapshot | null>(null);
  const [error, setError] = useState<string | null>(null);
  /** 触发验证码：后端已停下，等用户在应用内页面里手动过 */
  const [captchaUrl, setCaptchaUrl] = useState<string | null>(null);
  const [captchaBusy, setCaptchaBusy] = useState(false);
  const [busy, setBusy] = useState(false);
  const [faceTarget, setFaceTarget] = useState<FaceTarget | null>(null);
  const [faceBusy, setFaceBusy] = useState(false);
  const [faceError, setFaceError] = useState<string | null>(null);
  /** 上报通道固定走学习通网页口径，不再暴露切换开关 */
  const channel: ReportChannel = "web";
  /** 播放倍速：与通道一样只在建队列时生效 */
  const [speed, setSpeed] = useState<number>(loadSpeed);
  /** 系统悬浮窗授权；null = 还没查过（避免未查完就闪一下「未授权」） */
  const [overlayGranted, setOverlayGranted] = useState<boolean | null>(null);

  const courseKey = `${course.class_id}-${course.course_id}`;

  /** 进入刷课面板就确保后台扫描在跑（已有扫描结果直接复用） */
  useEffect(() => {
    let alive = true;
    setSnapshot(null);
    setQueue(null);
    setError(null);
    setCaptchaUrl(null);
    void startVideoScan(uid, course)
      .then((s) => {
        if (alive) setSnapshot(s);
      })
      .catch((e) => {
        if (alive) setError(String(e));
      });
    return () => {
      alive = false;
    };
    // courseKey 覆盖课程切换
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [uid, courseKey]);

  /**
   * 悬浮窗授权状态
   *
   * 授权在系统设置页完成，应用拿不到回调，只能在回到前台时重新查一次。
   * Android WebView 在 Activity 恢复时不一定触发 window 的 focus 事件，
   * 所以同时监听 visibilitychange；另外在「未授权」状态下每 1.5 秒补查一次，
   * 用户从设置页返回后界面会自动转成已授权，不需要手动刷新或重复点「去授权」。
   */
  useEffect(() => {
    if (!IS_ANDROID) return;
    let alive = true;
    const refresh = () => {
      void studyOverlayStatus()
        .then((granted) => {
          if (alive) setOverlayGranted(granted);
        })
        .catch((e) => {
          if (alive) setError(String(e));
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

  // 未授权时轮询：只查这一个原生开关，开销很小；一旦授上就停
  useEffect(() => {
    if (!IS_ANDROID || overlayGranted !== false) return;
    const timer = window.setInterval(() => {
      void studyOverlayStatus()
        .then((granted) => {
          if (granted) setOverlayGranted(true);
        })
        .catch(() => {
          // 轮询失败不覆盖已有状态，下一轮会重试
        });
    }, 1500);
    return () => window.clearInterval(timer);
  }, [overlayGranted]);

  /** 1200ms 轮询：扫描快照 + 队列快照一起拉，减少一次往返 */
  useEffect(() => {
    let alive = true;
    const tick = async () => {
      try {
        const [s, q] = await Promise.all([
          getVideoScan(uid, course),
          getStudyQueue(uid, course),
        ]);
        if (!alive) return;
        if (s !== null) {
          setSnapshot(s);
          if (s.captcha_url !== null) setCaptchaUrl(s.captcha_url);
          if (s.error !== null) setError(s.error);
        }
        if (q !== null) {
          setQueue(q);
          if (q.captcha_url !== null) setCaptchaUrl(q.captcha_url);
          if (q.error !== null) setError(q.error);
        }
      } catch (e) {
        if (alive) setError(String(e));
      }
    };
    const timer = window.setInterval(() => void tick(), 1200);
    void tick();
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [uid, courseKey]);

  /**
   * 一键刷课：把当前已发现的任务点排成队列，后端按真实观看节奏推进。
   *
   * 开跑之前先确认悬浮窗权限：刷课是全后台行为，没有系统悬浮窗用户既看不到
   * 当前进度，也没法停止（只能杀掉整个应用）。未授权时直接跳系统授权页，
   * 而不是等后端抛一个「请先去授权」的错误再让用户回来找入口。
   */
  const startQueue = async () => {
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
      const q = await startStudyQueue(uid, course, channel, speed);
      setQueue(q);
      if (q.captcha_url !== null) setCaptchaUrl(q.captcha_url);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  /** 切换倍速：一条队列里混用倍速，实测数据就没法对照了 */
  const pickSpeed = (next: number) => {
    if (queueRunning) return;
    setSpeed(next);
    setItem(SPEED_KEY, String(next));
  };

  /** 跳系统设置申请悬浮窗权限；回到应用后由 focus 事件刷新授权状态 */
  const grantOverlay = async () => {
    try {
      await openStudyOverlaySettings();
    } catch (e) {
      setError(String(e));
    }
  };

  /** 停止刷课：后端 1 秒内收尾，已上报的进度已落盘，下次接着跑 */
  const stopQueue = async () => {
    setBusy(true);
    try {
      const q = await stopStudyQueue(uid, course);
      if (q !== null) setQueue(q);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  /** 重新扫描：强制重扫本章节树，已有进度不会丢（缓存里比卡片读数大） */
  const rescan = async () => {
    setBusy(true);
    setError(null);
    try {
      const s = await startVideoScan(uid, course, true);
      setSnapshot(s);
      if (s.captcha_url !== null) setCaptchaUrl(s.captcha_url);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  /** 队列里某张卡片要求人脸：拍照过官方校验，通过后整队续跑 */
  const askFace = (item: StudyQueueItem) => {
    setFaceTarget({
      chapterId: item.chapter_id,
      reason: item.error ?? "该任务点要求学习通官方人脸识别",
    });
    setFaceError(null);
  };

  /** 应用内拍照 → 学习通官方人脸校验；通过后重启同一门课的队列 */
  const submitFace = async (jpegBase64: string) => {
    if (faceTarget === null) return;
    setFaceBusy(true);
    setFaceError(null);
    try {
      const res = await collectFace(uid, course, faceTarget.chapterId, jpegBase64);
      if (!res.passed) {
        setFaceError(res.message);
        return;
      }
      setFaceTarget(null);
      await startQueue();
    } catch (e) {
      setFaceError(String(e));
    } finally {
      setFaceBusy(false);
    }
  };

  /** 在应用内打开验证码页；验证后 Cookie 已同步回后端，重新扫描这门课 */
  const solveCaptcha = async () => {
    if (captchaUrl === null) return;
    setCaptchaBusy(true);
    setError(null);
    try {
      await openCaptcha(uid, captchaUrl);
      setCaptchaUrl(null);
      await rescan();
    } catch (e) {
      setError(String(e));
    } finally {
      setCaptchaBusy(false);
    }
  };

  const queueRunning = queue !== null && queue.running;
  const queueDone = queue === null ? 0 : queue.items.filter((i) => i.status === "done").length;
  const total = queue !== null ? queue.items.length : (snapshot?.items.length ?? 0);
  const overallPct = total === 0 ? 0 : Math.round((queueDone / total) * 100);
  const scanning = snapshot === null || !snapshot.finished;
  const scanPct =
    snapshot !== null && snapshot.total > 0
      ? Math.round((snapshot.current / snapshot.total) * 100)
      : null;

  /** 当前正在推进的任务点（没有队列时为空） */
  const currentItem =
    queue !== null && queue.current_index !== null
      ? (queue.items[queue.current_index] ?? null)
      : null;

  // 轮询本身每 700ms 触发一次重渲染，nowSec 就是插值的“当前时刻”
  const nowSec = Math.floor(Date.now() / 1000);

  /** 平台强制休息中：队列还活着，但心跳必须停，界面要给倒计时 */
  const restLeft = queue?.rest_until != null ? Math.max(0, queue.rest_until - nowSec) : null;

  const heroTitle =
    restLeft !== null
      ? "平台要求休息"
      : queueRunning
        ? "自动刷课中"
        : queue === null
          ? "准备就绪"
          : queue.finished
            ? "本门课已刷完"
            : queueDone > 0 || queue.items.some((i) => i.status === "pending")
              ? "已暂停"
              : "准备就绪";

  const heroSub =
    restLeft !== null
      ? `休息期间上报不计学时，还需 ${formatSec(restLeft)}，到点自动继续同一个视频`
      : queueRunning
        ? currentItem !== null
          ? `${currentItem.title || currentItem.chapter_name} · ${formatSec(shownProgress(currentItem, true, nowSec, queue?.speed ?? 1))} / ${formatSec(currentItem.duration)}`
          : "正在准备下一个任务点…"
        : queue === null
          ? scanning
            ? `正在扫描任务点，已发现 ${snapshot?.items.length ?? 0} 个`
            : `已发现 ${total} 个视频任务点，点「一键刷课」开始`
          : queue.blocked_reason !== null
            ? queue.blocked_reason
            : queue.finished
              ? `共 ${total} 个任务点全部完成，可关闭软件`
              : `${queueDone}/${total} 已完成，点「继续刷课」接着跑`;

  return (
    <div className="pad">
      {captchaUrl !== null && (
        <div className="banner banner-warn">
          <span>
            触发学习通验证码，队列已停下。
            {captchaBusy ? "正在等待验证结果…" : "请在打开的页面里完成验证，返回后自动重扫。"}
          </span>
          <button className="link" disabled={captchaBusy} onClick={() => void solveCaptcha()}>
            {captchaBusy ? "验证中…" : "去验证"}
          </button>
          <button className="link" disabled={captchaBusy} onClick={() => setCaptchaUrl(null)}>
            取消
          </button>
        </div>
      )}

      {snapshot !== null && snapshot.face_locked.length > 0 && faceTarget === null && (
        <div className="banner banner-warn">
          <span>
            有 {snapshot.face_locked.length} 张卡片被人脸识别挡住：
            {snapshot.face_locked[0].chapter_name} · 第{" "}
            {snapshot.face_locked[0].card_index + 1} 张。
          </span>
          <button
            className="link"
            onClick={() => {
              const first = snapshot.face_locked[0];
              setFaceTarget({
                chapterId: first.chapter_id,
                reason: "该卡片要求学习通官方人脸识别",
              });
              setFaceError(null);
            }}
          >
            去人脸识别
          </button>
        </div>
      )}

      {error !== null && (
        <div className="banner banner-error">
          {error}
          <button className="link" onClick={() => setError(null)}>
            知道了
          </button>
        </div>
      )}

      {/* 进度环 + 主操作 */}
      <section className={`pad-hero${queueRunning ? " is-live" : ""}`}>
        <div className="pad-rail">
          <div className="pad-ring" style={{ "--pct": overallPct } as CSSProperties}>
            <div className="pad-ring-inner">
              <span className="pad-ring-num">
                {overallPct}
                <i>%</i>
              </span>
              <span className="pad-ring-cap">
                {queueDone}/{total}
              </span>
            </div>
          </div>

          <div className="pad-rail-actions">
            {queueRunning ? (
              <button className="btn-primary pad-btn" disabled={busy} onClick={() => void stopQueue()}>
                {busy ? "停止中…" : "停止刷课"}
              </button>
            ) : (
              <button
                className="btn-primary pad-btn"
                disabled={busy || total === 0}
                onClick={() => void startQueue()}
              >
                {busy ? "启动中…" : queue === null || queueDone === 0 ? "一键刷课" : "继续刷课"}
              </button>
            )}
            <button
              className="btn-ghost pad-btn"
              disabled={busy || queueRunning || scanning}
              onClick={() => void rescan()}
            >
              {scanning ? "扫描中…" : "重新扫描"}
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
            <span className="pad-channel-label">上报通道</span>
            <span className="chip chip-ok">网页 API</span>
            <span className="pad-channel-note">
              固定使用学习通网页口径：桌面 UA + 播放页 Referer，与官方播放器一致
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
                  : `每秒进度按 ${speed} 秒上报；若服务端只认真实流逝时间，可能整段不落库`}
            </span>
          </div>
          {IS_ANDROID && overlayGranted !== null && (
            <div className="pad-channel">
              <span className="pad-channel-label">后台保活</span>
              <span className={overlayGranted ? "chip chip-ok" : "chip chip-warn"}>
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

      {/* 扫描进度条：扫到即入队，扫完收起 */}
      {scanning && (
        <div className="pad-scan">
          <div className="bar">
            <div className="bar-fill" style={{ width: scanPct === null ? "8%" : `${scanPct}%` }} />
          </div>
          <p className="hint">
            {snapshot === null
              ? "正在启动后台扫描…"
              : snapshot.total === 0
                ? "正在拉取章节树…"
                : `扫描中 ${snapshot.current}/${snapshot.total} 章 · 已发现 ${snapshot.items.length} 个任务点`}
            {queueRunning && " · 新任务点自动加入队尾"}
          </p>
        </div>
      )}

      {/* 任务点卡片：队列存在时显示队列状态，否则显示扫描结果 */}
      <div className="pad-list">
        <div className="pad-list-head">
          <span>{queue !== null ? "刷课队列" : "扫描到的任务点"}</span>
          <span className="chip">{total} 个</span>
        </div>

        {total === 0 &&
          (scanning ? (
            <div className="empty">
              <div className="spinner" />
              <p>正在扫描视频任务点…</p>
            </div>
          ) : (
            <div className="empty">
              <p className="big-dot">✓</p>
              <p>这门课没有未完成的视频任务点</p>
            </div>
          ))}

        {queue !== null
          ? queue.items.map((item, index) => {
              const live = queueRunning && item.status === "running";
              const shown = shownProgress(item, live, nowSec, queue.speed);
              return (
                <div
                  className={`pad-row${queue.current_index === index ? " queue-active" : ""}`}
                  key={item.object_id}
                >
                  <span className={`pad-row-num st-${item.status}`}>
                    {String(index + 1).padStart(2, "0")}
                  </span>
                  <div className="pad-row-main">
                    <div className="pad-row-top">
                      <span className="pad-row-title">{item.title || item.chapter_name}</span>
                      <span className={`pad-pill pill-${item.status}`}>
                        {statusLabel(item.status)}
                      </span>
                    </div>
                    <p className="pad-row-meta">
                      {item.chapter_name} · {formatSec(shown)} / {formatSec(item.duration)}
                    </p>
                    <div className="bar pad-bar">
                      <div className="bar-fill" style={{ width: `${itemPct(item, shown)}%` }} />
                    </div>
                    {item.error !== null && <p className="pad-row-err">{item.error}</p>}
                  </div>
                  {item.status === "face_required" && (
                    <button className="link" disabled={queueRunning} onClick={() => askFace(item)}>
                      去人脸
                    </button>
                  )}
                </div>
              );
            })
          : (snapshot?.items ?? []).map((task, index) => (
              <div className="pad-row" key={`${task.chapter_id}-${task.card_index}`}>
                <span className={`pad-row-num${task.is_passed ? " st-done" : ""}`}>
                  {String(index + 1).padStart(2, "0")}
                </span>
                <div className="pad-row-main">
                  <div className="pad-row-top">
                    <span className="pad-row-title">{task.title || task.card_title}</span>
                    <span className={`pad-pill ${task.is_passed ? "pill-done" : "pill-pending"}`}>
                      {task.is_passed ? "已完成" : "待刷"}
                    </span>
                  </div>
                  <p className="pad-row-meta">
                    {task.chapter_name} · 第 {task.card_index + 1} 张 ·{" "}
                    {formatSec(task.play_time_ms / 1000)} / {formatSec(task.duration)}
                  </p>
                  <div className="bar pad-bar">
                    <div
                      className="bar-fill"
                      style={{
                        width:
                          task.duration > 0
                            ? `${Math.min(100, Math.round((task.play_time_ms / 1000 / task.duration) * 100))}%`
                            : "0%",
                      }}
                    />
                  </div>
                </div>
              </div>
            ))}
      </div>

      {faceTarget !== null && (
        <FaceCaptureModal
          reason={faceTarget.reason}
          busy={faceBusy}
          error={faceError}
          onSubmit={(b64) => void submitFace(b64)}
          onCancel={() => {
            if (faceBusy) return;
            setFaceTarget(null);
            setFaceError(null);
          }}
        />
      )}
    </div>
  );
}
