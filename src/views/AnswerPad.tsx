import { useEffect, useMemo, useState, type CSSProperties } from "react";
import type {
  AiConfigView,
  AnswerPace,
  AnswerQueueItem,
  AnswerQueueSnapshot,
  AnswerStatus,
  Course,
  WorkTask,
} from "../types";
import {
  getAiConfig,
  getAnswerQueue,
  openCaptcha,
  openStudyOverlaySettings,
  scanWorkTasks,
  startAnswerQueue,
  stopAnswerQueue,
  studyOverlayStatus,
} from "../api";
import { loadPace } from "../answerPace";

interface Props {
  uid: string;
  /** 学习通课程（博思没有作业/章节测验通道） */
  course: Course;
}

/**
 * 扫描结果缓存（同一账号 + 课程，10 分钟）
 *
 * 章节测验/作业的集合一天里几乎不变，而每次切回这个 tab 都全量重扫
 * 就是把「章节 → 卡片」那一串 gas 请求再打一遍——这是验证码的主要来源之一。
 * 需要最新列表时用户自己点「重新扫描」。
 */
const SCAN_CACHE_MS = 10 * 60 * 1000;
const scanCache = new Map<string, { at: number; tasks: WorkTask[] }>();

/** 悬浮窗授权只在 Android 上存在 */
const IS_ANDROID = navigator.userAgent.includes("Android");

/**
 * 队列条目 → 扫描结果
 *
 * 历史记录里已经带了任务点的全部定位信息（章节、卡片序号、workid/jobid），
 * 所以「继续答题」不该等扫描：扫描要十几秒，这段时间 start() 拿不到 tasks，
 * 点按钮毫无反应，看起来就像队列卡死。
 */
function tasksFromQueue(queue: AnswerQueueSnapshot, course: Course): WorkTask[] {
  return queue.items.map((item) => ({
    course_name: course.name,
    course_id: course.course_id,
    class_id: course.class_id,
    chapter_id: item.chapter_id,
    chapter_name: item.chapter_name,
    card_index: item.card_index,
    card_title: item.title,
    work_id: item.work_id,
    job_id: item.job_id,
    work_type: item.work_type,
  }));
}

/** 答题状态 → 界面文案 */
function statusLabel(status: AnswerStatus): string {
  switch (status) {
    case "pending":
      return "待答";
    case "running":
      return "答题中";
    case "done":
      return "已交卷";
    case "failed":
      return "失败";
    case "skipped":
      // 服务端判定已批阅/已提交：这本身就是「完成」，不是我们放弃了
      return "已完成";
    case "need_review":
      // 死分支：后端（models.rs 的 AnswerStatus）只有 5 个变体，已明确不产出该状态，
      // 歧义一律以 `skipped` + error 文案下发。这里保留只为类型层收口与将来备用。
      return "待人工";
  }
}

/**
 * 「待人工」的统一说明
 *
 * 解析层宁可留白也不猜：模型给了答案但字母对不上选项时会走这条，
 * 用户看到的必须是「需要你确认」，不能是「失败」，也不能是「已完成」。
 * 明细文件：学习通作业落 `<作业任务目录>/answer-ambiguous.txt`（与 `q-<qid>/` 平级），
 * 人才呀认证页落该任务目录下的 `cert-ambiguous.txt`。
 */
const REVIEW_REASON = "模型给了答案但无法确定对应选项，已留白未提交，需人工确认（见 answer-ambiguous.txt）";

/**
 * 判定一张卡片是否「待人工」——**唯一有效判据**
 *
 * 后端最终选型（已拍定）：不新增 `AnswerStatus::NeedReview`，歧义项仍然下发
 * `status: "skipped"`，同时把「歧义」二字写进该项的 `error`/note
 * （歧义同样没写回答案，必须走「不自动交卷」闸门，故后端也会 `skipped_questions += 1`）。
 * 所以真正生效的是下面第二段：`skipped` + error 含歧义文案。
 *
 * 第一段 `item.status === "need_review"` 是**死分支**（后端永不产出该状态），
 * 留着只为类型层收口与将来若真加变体时不必回归；不要指望有人能把它点亮。
 *
 * 文案位置兜底：后端可能把歧义写进 `error`，也可能写进 `note`（进行中说明），
 * 两个字段都扫，免得落错字段时这批题在界面上变成「已完成」。
 */
function needsReview(item: AnswerQueueItem): boolean {
  if (item.status === "need_review") return true; // 死分支，见上方注释
  if (item.status !== "skipped") return false;
  return [item.error, item.note].some(
    (text) => text !== null && /歧义|待人工|ambiguous/i.test(text),
  );
}

/**
 * 课程详情 · 答题
 *
 * 与刷课（StudyPad）的分工：
 * 1. 扫描任务点在主进程做——只是读课程页面，不产生作答行为；
 * 2. 真正的作答在 `:core` 进程做——复用同一个前台 Service + 精确闹钟 + 系统悬浮窗，
 *    这样划掉最近任务、息屏都不会中断；
 * 3. 同一账号同一时间只允许刷课或答题其中一项，互斥由 `:core` 最终判定。
 */
export default function AnswerPad({ uid, course }: Props) {
  const [tasks, setTasks] = useState<WorkTask[] | null>(null);
  const [queue, setQueue] = useState<AnswerQueueSnapshot | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [captchaUrl, setCaptchaUrl] = useState<string | null>(null);
  const [captchaBusy, setCaptchaBusy] = useState(false);
  const [busy, setBusy] = useState(false);
  const [scanning, setScanning] = useState(false);
  /** 扫描进度：null = 还没拿到章节总数 */
  const [scanProgress, setScanProgress] = useState<{
    current: number;
    total: number;
  } | null>(null);
  // 节奏从全局配置读取：本页只展示，改在首页「智能体配置」
  const [pace] = useState<AnswerPace>(loadPace);
  const [ai, setAi] = useState<AiConfigView | null>(null);
  /** 系统悬浮窗授权；null = 还没查过 */
  const [overlayGranted, setOverlayGranted] = useState<boolean | null>(null);
  /**
   * 手动重扫后优先展示扫描结果
   *
   * 否则历史队列记录会一直盖在上面，用户看不到刚扫出来的新任务点。
   * 一旦重新开始队列，这个标记就清掉，回到「以队列为准」。
   */
  const [scanOverride, setScanOverride] = useState(false);
  /**
   * 队列列表筛选：默认看全部，「待人工」只在真有歧义题时才出现
   *
   * 歧义题不写回、不算失败，混在列表里很容易被当成「已答完」而漏掉，
   * 所以给一个一键收窄的入口，而不是弹窗打断。
   */
  const [queueFilter, setQueueFilter] = useState<"all" | "review">("all");

  const courseKey = `${course.class_id}-${course.course_id}`;
  /** 扫描缓存键：同一账号的同一门课 */
  const cacheKey = `${uid}-${courseKey}`;

  /** 进入答题面板：先读已有队列与 AI 配置，没有记录才扫描任务点 */
  useEffect(() => {
    let alive = true;
    setTasks(null);
    setQueue(null);
    setError(null);
    setCaptchaUrl(null);
    setScanOverride(false);
    setQueueFilter("all");

    void getAiConfig()
      .then((view) => {
        if (!alive) return;
        setAi(view);
      })
      .catch((e) => {
        if (alive) setError(String(e));
      });

    void (async () => {
      // 有历史记录就直接用它，不扫描：扫描要十几秒，这期间按钮点不动，
      // 用户会以为队列卡死。要最新列表时手动点「重新扫描」。
      let previous: AnswerQueueSnapshot | null = null;
      try {
        previous = await getAnswerQueue(uid, course);
      } catch {
        previous = null;
      }
      if (!alive) return;
      if (previous !== null) {
        setQueue(previous);
        setTasks(tasksFromQueue(previous, course));
        return;
      }
      await rescanIfNeeded(alive);
    })();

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

  /** 1200ms 轮询答题队列：数据全在 `:core`，这里只负责展示 */
  useEffect(() => {
    let alive = true;
    const tick = async () => {
      try {
        const q = await getAnswerQueue(uid, course);
        if (!alive || q === null) return;
        setQueue(q);
        if (q.captcha_url !== null) setCaptchaUrl(q.captcha_url);
        if (q.error !== null) setError(q.error);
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

  /** 缓存命中就直接用，避免每次切回 tab 都重扫一遍课程 */
  const rescanIfNeeded = async (alive = true) => {
    const cached = scanCache.get(cacheKey);
    if (cached !== undefined && Date.now() - cached.at < SCAN_CACHE_MS) {
      setTasks(cached.tasks);
      return;
    }
    await rescan(alive);
  };

  /** 重新扫描：章节树 → 作业卡片，只读不提交；每扫完一章就追加到列表 */
  const rescan = async (alive = true) => {
    setScanning(true);
    setError(null);
    // 手动重扫：先按扫描结果展示，别让历史队列记录盖住新扫到的任务点
    setScanOverride(true);
    // 清空旧结果：新任务点按章节分批追加上来，混着旧列表会出现重复项。
    // 置 null 而不是 []，让「还没扫到」与「扫完确实没有」在界面上可区分
    setTasks(null);
    setScanProgress(null);
    try {
      const list = await scanWorkTasks(uid, course, (event) => {
        if (!alive) return;
        setScanProgress({ current: event.current, total: event.total });
        if (event.tasks.length > 0) {
          setTasks((prev) => [...(prev ?? []), ...event.tasks]);
        }
      });
      if (!alive) return;
      // 以最终结果兜底：中途若丢了一帧，这里能把列表补完整
      scanCache.set(cacheKey, { at: Date.now(), tasks: list });
      setTasks(list);
    } catch (e) {
      if (alive) setError(String(e));
    } finally {
      if (alive) setScanning(false);
    }
  };

  /** 开始答题：先确认 AI 已接入与悬浮窗权限，再交给 `:core` 建队列 */
  const start = async () => {
    // 任务点列表只有两种来源：扫描结果，或历史队列记录（进入页面时已还原成 tasks）。
    // 都没有说明扫描还没回来——要说清楚，不能再像以前那样静默 return
    if (tasks === null) {
      setError(
        scanning
          ? "正在扫描作业任务点，等扫描结束再点开始（扫描有节流，会慢一些）"
          : "还没有任务点列表，请点「重新扫描」",
      );
      return;
    }
    if (tasks.length === 0) {
      setError("这门课没有待作答的作业或章节测验");
      return;
    }
    if (ai === null || !ai.configured) {
      setError("还没有接入 AI 模型：回首页 →「智能体配置」填写 API Key 后再开始");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      if (IS_ANDROID) {
        const granted = await studyOverlayStatus();
        setOverlayGranted(granted);
        if (!granted) {
          await openStudyOverlaySettings();
          setError("已打开「显示在其他应用上层」授权页，开启权限后回来再点一次开始答题");
          return;
        }
      }
      const q = await startAnswerQueue(uid, course, pace, tasks);
      setQueue(q);
      // 新队列已经建立，回到「以队列为准」的展示
      setScanOverride(false);
      if (q.captcha_url !== null) setCaptchaUrl(q.captcha_url);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  /** 停止答题：worker 在当前题结束后收尾，已交卷的任务点保留 */
  const stop = async () => {
    setBusy(true);
    try {
      const q = await stopAnswerQueue(uid, course);
      if (q !== null) setQueue(q);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  /** 跳系统设置申请悬浮窗权限；回到应用后由 focus 事件刷新授权状态 */
  const grantOverlay = async () => {
    try {
      await openStudyOverlaySettings();
    } catch (e) {
      setError(String(e));
    }
  };

  /** 在应用内打开验证码页；验证完成后重新点「开始答题」即可 */
  const solveCaptcha = async () => {
    if (captchaUrl === null) return;
    setCaptchaBusy(true);
    setError(null);
    try {
      await openCaptcha(uid, captchaUrl);
      setCaptchaUrl(null);
    } catch (e) {
      setError(String(e));
    } finally {
      setCaptchaBusy(false);
    }
  };

  /**
   * 展示口径：手动重扫后以扫描结果为准，否则以队列记录为准。
   *
   * 队列记录是「上次跑到哪」的快照，手动重扫是「现在有哪些任务点」，
   * 两者不可能都当主视图，用一个显式开关切换，避免老记录盖住新扫描。
   */
  const activeQueue = scanOverride ? null : queue;

  const queueRunning = activeQueue !== null && activeQueue.running;
  /** 队列在跑时以队列实际使用的节奏为准，避免开关和实际行为不一致 */
  const effectivePace: AnswerPace = activeQueue?.pace ?? pace;
  const paceNote = queueRunning
    ? effectivePace === "fast"
      ? "本队列快速答题：每题之间固定等 2 秒"
      : "本队列拟人答题：按题量与题型动态分配，每个任务点至少 1 分钟"
    : effectivePace === "fast"
      ? "每题之间固定等 2 秒，追求速度"
      : "按题量与题型动态分配，每个任务点至少 1 分钟";
  const { done, skipped, failed, review, total, current } = useMemo(() => {
    if (activeQueue === null) {
      return {
        done: 0,
        skipped: 0,
        failed: 0,
        review: 0,
        total: tasks?.length ?? 0,
        current: null,
      };
    }
    return {
      done: activeQueue.items.filter((item) => item.status === "done").length,
      // 待人工不算「已完成」：先把它们从 skipped 里摘出来，避免同一张卡片被算两次
      skipped: activeQueue.items.filter(
        (item) => item.status === "skipped" && !needsReview(item),
      ).length,
      failed: activeQueue.items.filter((item) => item.status === "failed").length,
      review: activeQueue.items.filter(needsReview).length,
      total: activeQueue.items.length,
      current:
        activeQueue.current_index !== null
          ? (activeQueue.items[activeQueue.current_index] ?? null)
          : null,
    };
  }, [activeQueue, tasks]);
  /** 交卷 + 服务端判定已完成，都算这个任务点做完了；待人工不算，进度环会停在那里 */
  const finishedCount = done + skipped;
  const overallPct = total === 0 ? 0 : Math.round((finishedCount / total) * 100);

  const heroTitle = queueRunning
    ? "AI 自动答题中"
    : activeQueue === null
      ? "准备就绪"
      : activeQueue.finished
        ? "本门课已答完"
        : "已暂停";

  const heroSub = queueRunning
    ? activeQueue !== null && activeQueue.skipped > 0
      ? `${activeQueue.skipped} 题没自动写回（歧义留白也算在内），已在悬浮窗等你手动提交`
      : current !== null
        ? `${current.title || current.chapter_name} · 已答 ${current.answered}/${current.total} 题`
        : "正在准备下一份作业…"
    : activeQueue === null
      ? scanning
        ? "正在扫描作业任务点…"
        : `已发现 ${tasks?.length ?? 0} 个作业任务点，点「开始答题」`
      : activeQueue.error !== null
        ? activeQueue.error
        : activeQueue.finished
          ? `共 ${total} 个任务点：交卷 ${done} · 已完成 ${skipped} · 失败 ${failed}${
              review > 0 ? ` · 待人工 ${review}` : ""
            }`
          : `${finishedCount}/${total} 已完成${
              review > 0 ? `，另有 ${review} 张卡片要人工确认` : ""
            }，点「继续答题」接着跑`;

  return (
    <div className="pad">
      {captchaUrl !== null && (
        <div className="banner banner-warn">
          <span>
            触发学习通验证码，答题队列已停下。
            {captchaBusy ? "正在等待验证结果…" : "请在打开的页面里完成验证，返回后重新开始。"}
          </span>
          <button className="link" disabled={captchaBusy} onClick={() => void solveCaptcha()}>
            {captchaBusy ? "验证中…" : "去验证"}
          </button>
          <button className="link" disabled={captchaBusy} onClick={() => setCaptchaUrl(null)}>
            取消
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
                {finishedCount}/{total}
              </span>
            </div>
          </div>

          <div className="pad-rail-actions">
            {queueRunning ? (
              <button className="btn-primary pad-btn" disabled={busy} onClick={() => void stop()}>
                {busy ? "停止中…" : "停止答题"}
              </button>
            ) : (
              <button
                className="btn-primary pad-btn"
                disabled={busy || total === 0}
                onClick={() => void start()}
              >
                {busy ? "启动中…" : activeQueue === null || finishedCount === 0 ? "开始答题" : "继续答题"}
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
            <span className="pad-channel-label">答题节奏</span>
            <span className="chip">{effectivePace === "fast" ? "快速" : "拟人"}</span>
            <span className="pad-channel-note">
              {paceNote}；在首页「智能体配置」里修改，所有自动答题通用
            </span>
          </div>

          <div className="pad-channel">
            <span className="pad-channel-label">AI 模型</span>
            <span className={ai?.configured ? "chip chip-ok" : "chip chip-warn"}>
              {ai === null ? "读取中…" : ai.configured ? `已接入 · ${ai.model}` : "未接入"}
            </span>
            <span className="pad-channel-note">
              {ai?.configured
                ? `Key ${ai.api_key_masked}，只保存在本机；每题单独询问模型，不带上下文`
                : "答题需要模型理解题目与图片选项，回首页「智能体配置」填写 API Key"}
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
                答题期间与刷课共用同一个系统悬浮窗：划掉最近任务、息屏都不会中断，悬浮窗上可直接停止
              </span>
            </div>
          )}
        </div>
      </section>

      {/* 扫描进度：每扫完一章推进一次，扫到的任务点已经实时出现在下面的列表里 */}
      {scanning && (
        <div className="pad-scan">
          <div className="bar">
            <div
              className="bar-fill"
              style={{
                width:
                  scanProgress !== null && scanProgress.total > 0
                    ? `${Math.round(
                        (scanProgress.current / scanProgress.total) * 100,
                      )}%`
                    : "8%",
              }}
            />
          </div>
          <p className="hint">
            {scanProgress === null
              ? "正在拉取章节树…"
              : `已扫描 ${scanProgress.current}/${scanProgress.total} 章 · 已发现 ${tasks?.length ?? 0} 个任务点`}
          </p>
        </div>
      )}

      {/* 任务点卡片：队列存在时显示队列状态，否则显示扫描结果 */}
      <div className="pad-list">
        <div className="pad-list-head">
          <span>{activeQueue !== null ? "答题队列" : "扫描到的作业"}</span>
          {activeQueue !== null && review > 0 && (
            <div className="pad-filter">
              <button
                type="button"
                className={`chip pad-filter-btn${queueFilter === "all" ? " is-on" : ""}`}
                onClick={() => setQueueFilter("all")}
              >
                全部
              </button>
              <button
                type="button"
                className={`chip pad-filter-btn pad-filter-review${
                  queueFilter === "review" ? " is-on" : ""
                }`}
                onClick={() => setQueueFilter("review")}
              >
                待人工 {review} 张
              </button>
            </div>
          )}
          <span className="chip">{total} 个</span>
        </div>

        {activeQueue !== null && review > 0 && (
          <p className="pad-review-tip">
            待人工 = 模型确实给了答案，但字母对不上任何选项，按设计不会自动提交；
            与「待答」（模型还没作答）不是一回事。确认后请在悬浮窗里手动作答，
            明细见该作业任务目录下的 answer-ambiguous.txt（与该作业的 q-&lt;qid&gt;/ 平级）。
            这里的 N 是<strong>作业卡片数</strong>，
            answer-ambiguous.txt 记的是<strong>题数</strong>——一张卡片里有 3 道歧义题时这里只算 1，
            两处数字不必相等。
          </p>
        )}

        {activeQueue !== null && queueFilter === "review" && review === 0 && (
          <div className="empty">
            <p>当前没有待人工的任务点</p>
            <button className="link" onClick={() => setQueueFilter("all")}>
              看全部
            </button>
          </div>
        )}

        {total === 0 &&
          (scanning ? (
            <div className="empty empty-scan">
              {/* 空白期给一句明确的水印提示，避免看起来像卡死 */}
              <div className="scan-watermark" aria-hidden="true">
                {[0, 1, 2, 3].map((i) => (
                  <span key={i}>正在获取任务点信息，请稍等片刻</span>
                ))}
              </div>
              <div className="spinner" />
              <p className="hint">
                {scanProgress !== null && scanProgress.total > 0
                  ? `已扫描 ${scanProgress.current}/${scanProgress.total} 章，暂未发现作业`
                  : "正在拉取章节树…"}
              </p>
            </div>
          ) : (
            <div className="empty">
              <p className="big-dot">✓</p>
              <p>这门课没有待作答的作业或章节测验</p>
            </div>
          ))}

        {activeQueue !== null
          ? activeQueue.items
              .map((item, index) => ({ item, index }))
              .filter(({ item }) => queueFilter === "all" || needsReview(item))
              .map(({ item, index }) => {
                const reviewItem = needsReview(item);
                /** 歧义卡片单独一套状态：既不是「已完成」也不是「失败」，不能算进进度 */
                const status: AnswerStatus = reviewItem ? "need_review" : item.status;
                const completed =
                  item.status === "done" || (item.status === "skipped" && !reviewItem);
                const pct = completed
                  ? 100
                  : item.total > 0
                    ? Math.min(100, Math.round((item.answered / item.total) * 100))
                    : 0;
                return (
                  <div
                    className={`pad-row${activeQueue.current_index === index ? " queue-active" : ""}${
                      reviewItem ? " pad-row-review-row" : ""
                    }`}
                    key={item.work_id}
                  >
                    <span className={`pad-row-num st-${status}`}>
                      {String(index + 1).padStart(2, "0")}
                    </span>
                    <div className="pad-row-main">
                      <div className="pad-row-top">
                        <span className="pad-row-title">{item.title || item.chapter_name}</span>
                        <span className={`pad-pill pill-${status}`}>{statusLabel(status)}</span>
                      </div>
                      <p className="pad-row-meta">
                        {item.chapter_name} · 第 {item.card_index + 1} 张
                        {reviewItem
                          ? " · 答案有歧义，未写回"
                          : item.status === "skipped"
                            ? " · 服务端判定已完成，未调用模型"
                            : item.total > 0 && ` · 已答 ${item.answered}/${item.total} 题`}
                        {item.score !== null && ` · ${item.score}`}
                      </p>
                      <div className="bar pad-bar">
                        <div className="bar-fill" style={{ width: `${pct}%` }} />
                      </div>
                      {reviewItem && <p className="pad-row-review">{REVIEW_REASON}</p>}
                      {item.note !== null && (
                        <p className={reviewItem ? "pad-row-review" : "pad-row-note"}>
                          {item.note}
                        </p>
                      )}
                      {item.error !== null && (
                        <p className={reviewItem ? "pad-row-review" : "pad-row-err"}>
                          {item.error}
                        </p>
                      )}
                    </div>
                  </div>
                );
              })
          : (tasks ?? []).map((task, index) => (
              <div className="pad-row" key={task.work_id}>
                <span className="pad-row-num st-pending">
                  {String(index + 1).padStart(2, "0")}
                </span>
                <div className="pad-row-main">
                  <div className="pad-row-top">
                    <span className="pad-row-title">{task.card_title || task.chapter_name}</span>
                    <span className="pad-pill pill-pending">{task.work_type || "作业"}</span>
                  </div>
                  <p className="pad-row-meta">
                    {task.chapter_name} · 第 {task.card_index + 1} 张
                  </p>
                </div>
              </div>
            ))}
      </div>
    </div>
  );
}
