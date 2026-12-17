import {
  useEffect,
  useRef,
  useState,
  type CSSProperties,
  type PointerEvent as ReactPointerEvent,
} from "react";
import { currentMonitor, getCurrentWindow, LogicalPosition, LogicalSize } from "@tauri-apps/api/window";
import { getItem, setItem } from "../qqstore";
import { listen } from "@tauri-apps/api/event";
import type {
  AnswerQueueSnapshot,
  OverlayActivity,
  QuizQueueSnapshot,
  RenCaiYaHomeworkQueueSnapshot,
  RenCaiYaStudyQueueSnapshot,
  StudyQueueSnapshot,
  SurveyQueueSnapshot,
  WebAnswerTask,
  WorkQueueSnapshot,
} from "../types";
import {
  getOverlayActivity,
  getWebAnswerTask,
  listAnswerQueues,
  listQuizQueues,
  listRenCaiYaHomeworkQueues,
  listRenCaiYaStudyQueues,
  listStudyQueues,
  listSurveyQueues,
  listWorkQueues,
  stopAnswerQueue,
  stopQuizQueue,
  stopRenCaiYaHomeworkQueue,
  stopRenCaiYaStudyQueue,
  stopStudyQueue,
  stopSurveyQueue,
  stopWebAnswer,
  stopWorkQueue,
  watchOverlayClose,
  watchTasksRunning,
} from "../api";

/** 秒 → h:mm:ss / m:ss */
function formatSec(total: number): string {
  const s = Math.max(0, Math.floor(total));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  const mm = h > 0 ? String(m).padStart(2, "0") : String(m);
  return `${h > 0 ? `${h}:` : ""}${mm}:${String(sec).padStart(2, "0")}`;
}

/** 三档窗口尺寸（逻辑像素），与 styles.css 的 .watch-float / .watch-mini / .watch-edge 同源 */
// 工具调用签的形状：`run_command 4.2s`（后端 ToolCall 事件的固定文案）。
// 这类签名属于对话流里的工具卡，不进顶部动作签——顶部只留安全/判断类事件。
const TOOL_SIG = /^[\w.-]+ \d+(?:\.\d+)?s\b/;

const CARD_W = 300;
const CARD_H = 420;
const MINI_SIZE = 56;
/** 贴边细条：安卓端 EdgeBarView 同款（那边 10dp×110dp，这里留 12px 容纳发丝边） */
const EDGE_W = 12;
const EDGE_H = 110;

/** 位置存档（逻辑坐标）：拖过一次之后固定，下次建窗由前端自己恢复 */
const POS_KEY = "qingqian.watch.position";

/** 形态存档：建窗后按它恢复成 卡片 / 胶囊 / 贴边 */
const MODE_KEY = "qingqian.watch.mode";

/** 贴边细条贴在哪一侧：-1 左、1 右 */
const EDGE_KEY = "qingqian.watch.edge";

/** 拖停点距屏幕左右边缘 ≤24 逻辑px 就吸成贴边细条（不是软件窗口边） */
const EDGE_SNAP_PX = 24;

/** 贴边后拖离边缘 >48 逻辑px 才还原：和进入阈值留出迟滞量，避免在临界点来回抖 */
const EDGE_EXIT_PX = 48;

interface Spot {
  x: number;
  y: number;
}

function loadSpot(): Spot | null {
  try {
    const raw = getItem(POS_KEY);
    if (!raw) return null;
    const value: unknown = JSON.parse(raw);
    if (
      typeof value === "object" &&
      value !== null &&
      typeof (value as Spot).x === "number" &&
      typeof (value as Spot).y === "number"
    ) {
      return { x: (value as Spot).x, y: (value as Spot).y };
    }
  } catch {
    // 存储被禁用或内容损坏：回 Rust 的默认位置（主显示器右下角）
  }
  return null;
}

function saveSpot(spot: Spot) {
  try {
    setItem(POS_KEY, JSON.stringify(spot));
  } catch {
    // 存储被禁用：下次回默认位置，不影响主流程
  }
}

/** 悬浮窗三形态：1 卡片 / 2 胶囊 / 3 贴边细条（与安卓端 CARD / MINI / EDGE 同构） */
type Mode = "card" | "mini" | "edge";

function loadMode(): Mode {
  try {
    const raw = getItem(MODE_KEY);
    if (raw === "mini" || raw === "edge") return raw;
  } catch {
    // 存储被禁用：回卡片
  }
  return "card";
}

function saveMode(mode: Mode, side: -1 | 1) {
  try {
    setItem(MODE_KEY, mode);
    if (mode === "edge") setItem(EDGE_KEY, String(side));
  } catch {
    // 存储被禁用：下次回卡片
  }
}

function loadEdgeSide(): -1 | 1 {
  try {
    return getItem(EDGE_KEY) === "1" ? 1 : -1;
  } catch {
    return -1;
  }
}

/**
 * 把窗口位置夹进所在显示器（逻辑坐标）：展开变大后底部可能越界，
 * 拖到副屏一半也可能留在外面。
 */
async function clampWindow(): Promise<void> {
  const win = getCurrentWindow();
  try {
    const mon = await currentMonitor();
    if (!mon) return;
    const sf = await win.scaleFactor();
    const pos = (await win.outerPosition()).toLogical(sf);
    const monPos = mon.position.toLogical(sf);
    const monSize = mon.size.toLogical(sf);
    const size = (await win.innerSize()).toLogical(sf);
    const x = Math.min(
      Math.max(pos.x, monPos.x),
      Math.max(monPos.x, monPos.x + monSize.width - size.width),
    );
    const y = Math.min(
      Math.max(pos.y, monPos.y),
      Math.max(monPos.y, monPos.y + monSize.height - size.height),
    );
    if (x !== pos.x || y !== pos.y) await win.setPosition(new LogicalPosition(x, y));
  } catch {
    // Monitor 读取失败或权限未就绪：跳过本轮
  }
}

/**
 * 一张卡对应一个队列的展示模型（照设计稿的卡片解剖组织）。
 *
 * 多类队列同时跑时不并排堆叠，而是「一张卡 + 头部 i/N 切换」：
 * 设计稿本来就是单任务的卡，堆多段会把卡片撑成一列列表，失去它「压住题面的一纸」的形态。
 */
interface CardVM {
  key: string;
  kind: "study" | "answer" | "work" | "homework";
  /** 卡片左上角的类型名：自动刷课 / 答题助手 / 作业答题 / 博思作业 */
  title: string;
  /** 头部右侧的问号位：课程名或当前题面 */
  name: string;
  countNow: number;
  countTotal: number;
  pct: number;
  running: boolean;
  error: string | null;
  stopping: boolean;
  /** 刷课大字播报；答题类为空，改由对话流承担主视觉 */
  lead: string;
  leadWarn: boolean;
  sub: string;
  /** 脚注上方的一行事实（交卷数 / 上传文件 / 任务点累计） */
  history: string;
  /** 胶囊一行字 */
  mini: string;
  stop: () => void | Promise<void>;
}

/**
 * PC 端答题系统悬浮窗。
 *
 * 这个组件只在 `watch-overlay` 窗口里渲染：Rust 侧（`watch_overlay.rs`）建窗时注入
 * `window.__watchOverlay = true`，`main.tsx` 据此跳过 App / UpdateGate。
 *
 * ## 这是一个真正的系统悬浮窗
 *
 * 透明、无边框、置顶的独立 Tauri 窗口：可以拖出软件窗口、压在其他软件之上、
 * 贴着「屏幕」边缘吸附（不是软件窗口的边）。整窗拖动走 `startDragging`。
 * 三形态与安卓端同构，同一个窗口只是 resize + 移动：
 * 卡片（300×420）↔ 胶囊（56×56，双击展开）↔ 贴边细条（12×110，进细条前是什么
 * 形态拉出来就还原成什么形态）。
 *
 * ## 强链接（窗口存在 ⇔ 任务在进行）
 *
 * 窗口由 Rust 对账线程按「任务在跑」建出；任务全部结束后 Rust 发
 * `watch-overlay-done`，这里展示完成态并在 2.5s 后调用 `watch_overlay_close`
 * 自毁（Rust 侧会用同一份判定二次确认，收口瞬间又起任务则回到卡片）。
 * Alt+F4 在任务运行中被 Rust 拦下——窗口消失只发生在任务结束之后。
 *
 * 数据与旧的应用内悬浮窗完全同源：四类队列内存快照 + 智能体动作流，
 * 所以不依赖主窗口停在哪一页。
 */
export default function WatchOverlayWindow() {
  const [queues, setQueues] = useState<StudyQueueSnapshot[]>([]);
  const [answers, setAnswers] = useState<AnswerQueueSnapshot[]>([]);
  const [works, setWorks] = useState<WorkQueueSnapshot[]>([]);
  // 博思（人才呀）作业队列：客观题逐题作答，主观作业生成文件后上传
  const [homeworks, setHomeworks] = useState<RenCaiYaHomeworkQueueSnapshot[]>([]);
  // 人才呀刷课队列：此前悬浮窗上没有这张卡，人才呀刷课跑起来时窗口只会停在「正在同步任务状态…」
  const [rcStudies, setRcStudies] = useState<RenCaiYaStudyQueueSnapshot[]>([]);
  const [surveys, setSurveys] = useState<SurveyQueueSnapshot[]>([]);
  const [quizzes, setQuizzes] = useState<QuizQueueSnapshot[]>([]);
  // 网页答题（内置浏览器页内 AI 作答）：非队列，单独一路在跑标记
  const [webTask, setWebTask] = useState<WebAnswerTask | null>(null);
  const [webStopping, setWebStopping] = useState(false);
  const [activity, setActivity] = useState<OverlayActivity>({
    lines: [],
    blocks: [],
  });
  /** 悬浮窗形态：卡片 / 胶囊 / 贴边细条；同一个窗口，只是 resize + 移动 */
  const [mode, setMode] = useState<Mode>("card");
  /** 贴边细条贴在哪一侧 */
  const [edgeSide, setEdgeSide] = useState<-1 | 1>(-1);
  /** 进入贴边前的形态：拉出来要还原成它（卡片来的回卡片，胶囊来的回胶囊） */
  const [edgePrev, setEdgePrev] = useState<Mode>("card");
  const [busy, setBusy] = useState(false);
  /** 多队列时当前展开的是哪一张（头部 i/N 切换） */
  const [cardIdx, setCardIdx] = useState(0);
  /** 任务全部结束：Rust 对账线程发来 done，展示完成态后自动关窗 */
  const [done, setDone] = useState(false);
  // 拖动按下的时刻：松开后 300ms 内的 click 才算「点了一下」，拖完的 click 被忽略
  const pressAt = useRef(0);
  // onMoved 监听只注册一次，回调里读 ref 拿最新形态（与 App.tsx 的 backState 同一手法）
  const modeRef = useRef<Mode>("card");
  modeRef.current = mode;
  const edgePrevRef = useRef<Mode>("card");
  edgePrevRef.current = edgePrev;
  // 对话流滚动容器：跟随时贴底，用户向上翻走就暂停
  const streamRef = useRef<HTMLDivElement | null>(null);
  const stickRef = useRef(true);
  const [atBottom, setAtBottom] = useState(true);
  const [canUp, setCanUp] = useState(false);

  // ---- 窗口级基建：透明背景、恢复位置与收起态、拖动吸附 ----

  useEffect(() => {
    // 窗口本身是透明的，页面背景必须也透明，否则会盖住桌面
    document.documentElement.classList.add("watch-overlay-root");
    void (async () => {
      const win = getCurrentWindow();
      try {
        const mode0 = loadMode();
        setMode(mode0);
        if (mode0 === "edge") {
          const side = loadEdgeSide();
          setEdgeSide(side);
          // 上次是贴边收起的：直接摆回细条，y 用上次存的位置
          const spot = loadSpot();
          await placeEdge(side, spot?.y);
          return;
        }
        if (mode0 === "mini") await win.setSize(new LogicalSize(MINI_SIZE, MINI_SIZE));
        const spot = loadSpot();
        if (spot) await win.setPosition(new LogicalPosition(spot.x, spot.y));
      } catch {
        // 首帧权限未就绪等：位置用 Rust 建窗时的默认（主显示器右下角）
      }
    })();
  }, []);

  // 拖动结束（onMoved 停止 150ms）后的形态判定，整个状态机就在这里：
  //
  // - 卡片/胶囊：距屏幕左右边缘 ≤24px → 吸成贴边细条（记住来时形态）；
  //   否则夹在屏内 + 位置存档。
  // - 贴边细条：拖离边缘 >48px（迟滞量，防止在临界点来回抖）→ 还原成
  //   贴边前的形态；仍在边上 → 吸回边缘、y 夹在屏内。
  useEffect(() => {
    const win = getCurrentWindow();
    let timer = 0;
    const un = win.onMoved(() => {
      window.clearTimeout(timer);
      timer = window.setTimeout(async () => {
        try {
          const mon = await currentMonitor();
          if (!mon) return;
          const sf = await win.scaleFactor();
          const pos = (await win.outerPosition()).toLogical(sf);
          const monPos = mon.position.toLogical(sf);
          const monSize = mon.size.toLogical(sf);
          const size = (await win.innerSize()).toLogical(sf);
          const distLeft = pos.x - monPos.x;
          const distRight = monPos.x + monSize.width - (pos.x + size.width);
          if (modeRef.current === "edge") {
            if (Math.min(distLeft, distRight) > EDGE_EXIT_PX) {
              // 拉出来了：还原成贴边前的形态（卡片来的回卡片，胶囊来的回胶囊）
              void applyMode(edgePrevRef.current);
              return;
            }
            // 仍在边上：吸回边缘，y 夹在屏内
            const side: -1 | 1 = distLeft <= distRight ? -1 : 1;
            const x = side < 0 ? monPos.x : monPos.x + monSize.width - size.width;
            const y = Math.min(
              Math.max(pos.y, monPos.y),
              Math.max(monPos.y, monPos.y + monSize.height - size.height),
            );
            if (x !== pos.x || y !== pos.y) {
              await win.setPosition(new LogicalPosition(x, y));
            }
            saveSpot({ x, y });
            return;
          }
          if (distLeft <= EDGE_SNAP_PX || distRight <= EDGE_SNAP_PX) {
            // 贴边收成细条：记住从哪个形态来，拉出来时还原
            setEdgePrev(modeRef.current);
            void applyMode("edge", distLeft <= distRight ? -1 : 1);
            return;
          }
          // 普通位置：夹在屏内 + 位置存档
          const x = Math.min(
            Math.max(pos.x, monPos.x),
            Math.max(monPos.x, monPos.x + monSize.width - size.width),
          );
          const y = Math.min(
            Math.max(pos.y, monPos.y),
            Math.max(monPos.y, monPos.y + monSize.height - size.height),
          );
          if (x !== pos.x || y !== pos.y) {
            await win.setPosition(new LogicalPosition(x, y));
          }
          saveSpot({ x, y });
        } catch {
          // 权限或 Monitor 缺失：本轮不做判定
        }
      }, 150);
    });
    return () => {
      void un.then((off) => off());
      window.clearTimeout(timer);
    };
  }, []);

  // 整窗拖动：按下头部（或胶囊/细条）就交给系统的拖动循环。
  // 头部里的按钮（切换签）不参与拖动；胶囊与细条自己既是把手又是
  // 「双击还原」的按钮，用按压时长区分拖动与点击。
  const dragFrom = (event: ReactPointerEvent<HTMLElement>) => {
    if ((event.target as HTMLElement).closest("button") !== null) return;
    pressAt.current = Date.now();
    void getCurrentWindow().startDragging();
  };

  const barPress = () => {
    pressAt.current = Date.now();
    void getCurrentWindow().startDragging();
  };

  /** 把窗口摆成贴边细条：flush 到屏幕左/右边缘，y 夹在屏内 */
  const placeEdge = async (side: -1 | 1, wantY?: number) => {
    const win = getCurrentWindow();
    const mon = await currentMonitor();
    if (!mon) return;
    const sf = await win.scaleFactor();
    const monPos = mon.position.toLogical(sf);
    const monSize = mon.size.toLogical(sf);
    const pos = (await win.outerPosition()).toLogical(sf);
    await win.setSize(new LogicalSize(EDGE_W, EDGE_H));
    const y = Math.min(
      Math.max(wantY ?? pos.y, monPos.y),
      Math.max(monPos.y, monPos.y + monSize.height - EDGE_H),
    );
    const x = side < 0 ? monPos.x : monPos.x + monSize.width - EDGE_W;
    await win.setPosition(new LogicalPosition(x, y));
  };

  /** 形态切换：同一个窗口 resize（贴边还要 flush 到屏幕边缘）+ 存档 */
  const applyMode = async (next: Mode, side?: -1 | 1) => {
    setMode(next);
    const theSide = side ?? edgeSide;
    if (next === "edge") setEdgeSide(theSide);
    saveMode(next, theSide);
    const win = getCurrentWindow();
    try {
      if (next === "edge") {
        await placeEdge(theSide);
      } else {
        await win.setSize(
          new LogicalSize(
            next === "mini" ? MINI_SIZE : CARD_W,
            next === "mini" ? MINI_SIZE : CARD_H,
          ),
        );
        // 变大后可能越界（贴边还原时细条贴在屏幕最边上），拉回屏内
        await clampWindow();
      }
    } catch {
      // resize 失败：形态状态保持，下一轮对账不会重建窗口
    }
  };

  /** 从贴边还原：回到贴边前的形态（卡片来的回卡片，胶囊来的回胶囊） */
  const restoreFromEdge = () => applyMode(edgePrevRef.current);

  // 双击判定：两次 click 间隔 <400ms 才算双击。
  // 拖完松手的那次 click 已被按压时长（≥300ms）挡在下面这一行，不会污染判定。
  const lastTap = useRef(0);
  const isDoubleClick = () => {
    const now = Date.now();
    if (now - lastTap.current < 400) {
      lastTap.current = 0;
      return true;
    }
    lastTap.current = now;
    return false;
  };

  /** 双击胶囊 → 展开成卡片（单击不响应，防止拖完误触） */
  const onMiniClick = () => {
    if (Date.now() - pressAt.current >= 300) return;
    if (isDoubleClick()) void applyMode("card");
  };

  /** 双击细条 → 还原成贴边前的形态 */
  const onEdgeClick = () => {
    if (Date.now() - pressAt.current >= 300) return;
    if (isDoubleClick()) void restoreFromEdge();
  };

  // ---- 强链接收口：任务全部结束 → 完成态 → 2.5s 后自毁 ----

  useEffect(() => {
    const un = listen("watch-overlay-done", () => {
      // 完成态要在卡片大小上展示：细条/胶囊里那两行字看不清
      if (modeRef.current !== "card") void applyMode("card");
      setDone(true);
    });
    return () => {
      void un.then((off) => off());
    };
  }, []);

  useEffect(() => {
    if (!done) return;
    const timer = window.setTimeout(async () => {
      try {
        // 收口瞬间又起了新任务：回到卡片（Rust 的 watch_overlay_close 也会用
        // 同一份 has_running_tasks 二次确认，这是同一判定的双端一致性）
        if (await watchTasksRunning()) {
          setDone(false);
        } else {
          await watchOverlayClose();
        }
      } catch {
        // 关闭失败：窗口留着，对账线程下一轮会再发 done
      }
    }, 2500);
    return () => window.clearTimeout(timer);
  }, [done]);

  // 新内容到达时贴底跟随；只有 activity 变化才触发，不依赖每秒轮询
  useEffect(() => {
    const el = streamRef.current;
    if (el === null || !stickRef.current) return;
    el.scrollTop = el.scrollHeight;
  }, [activity]);

  /** 用户翻动对话流：翻离底部就暂停跟随并浮出「回到最新」 */
  const onStreamScroll = () => {
    const el = streamRef.current;
    if (el === null) return;
    const bottom = el.scrollTop + el.clientHeight >= el.scrollHeight - 28;
    stickRef.current = bottom;
    setAtBottom(bottom);
    setCanUp(el.scrollHeight - el.clientHeight > 8 && el.scrollTop > 4);
  };

  const backToLatest = () => {
    stickRef.current = true;
    const el = streamRef.current;
    if (el !== null) el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
    setAtBottom(true);
  };

  // ---- 打字机：快照是「目标文本」，这里按帧逐字吐出来 ----
  // 轮询按批到达，直接渲染就是「一整段蹦出」；这里把最后一块当目标，
  // 用 rAF 逐字推进，积压越多走得越快——连续滚动，又不会越落越远。
  const lastBlock = activity.blocks[activity.blocks.length - 1];
  const streamTarget =
    lastBlock !== undefined && (lastBlock.kind === "text" || lastBlock.kind === "think")
      ? lastBlock.text
      : "";
  const targetRef = useRef("");
  const shownRef = useRef(0);
  const [typedCount, setTypedCount] = useState(0);
  // 换块（新一轮正文 / 新思考段）时从头打
  const streamKey = `${activity.blocks.length}:${lastBlock?.kind ?? ""}`;

  useEffect(() => {
    targetRef.current = streamTarget;
  }, [streamTarget]);

  useEffect(() => {
    shownRef.current = 0;
    setTypedCount(0);
  }, [streamKey]);

  useEffect(() => {
    let frame = 0;
    const step = () => {
      const target = targetRef.current;
      if (shownRef.current < target.length) {
        const backlog = target.length - shownRef.current;
        const stepChars = Math.max(1, Math.ceil(backlog / 10));
        shownRef.current = Math.min(target.length, shownRef.current + stepChars);
        setTypedCount(shownRef.current);
      }
      frame = window.requestAnimationFrame(step);
    };
    frame = window.requestAnimationFrame(step);
    return () => window.cancelAnimationFrame(frame);
  }, []);

  // 逐字生长时同样贴底跟随
  useEffect(() => {
    const el = streamRef.current;
    if (el !== null && stickRef.current) el.scrollTop = el.scrollHeight;
  }, [typedCount]);

  useEffect(() => {
    let alive = true;
    const tick = async () => {
      // 各类任务并行拉：都只是内存快照，互不依赖
      const [study, answer, work, homework, rcStudy, survey, quiz, web] =
        await Promise.allSettled([
          listStudyQueues(),
          listAnswerQueues(),
          listWorkQueues(),
          listRenCaiYaHomeworkQueues(),
          listRenCaiYaStudyQueues(),
          listSurveyQueues(),
          listQuizQueues(),
          getWebAnswerTask(),
        ]);
      if (!alive) return;
      // 悬浮窗是辅助展示，某一类轮询失败不打扰用户，下一轮会重试
      if (study.status === "fulfilled") setQueues(study.value);
      if (answer.status === "fulfilled") setAnswers(answer.value);
      if (work.status === "fulfilled") setWorks(work.value);
      if (homework.status === "fulfilled") setHomeworks(homework.value);
      if (rcStudy.status === "fulfilled") setRcStudies(rcStudy.value);
      if (survey.status === "fulfilled") setSurveys(survey.value);
      if (quiz.status === "fulfilled") setQuizzes(quiz.value);
      if (web.status === "fulfilled") {
        setWebTask(web.value);
        // 任务收尾后复位「停止中」：卡片随 webTask 变 null 一起消失
        if (web.value === null) setWebStopping(false);
      }
    };
    const timer = window.setInterval(() => void tick(), 1000);
    void tick();
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, []);

  // 动作流单独拉，节奏比队列快：模型分片来得密，拉得稀就只能是「一段一段蹦」
  useEffect(() => {
    let alive = true;
    const tick = async () => {
      const act = await getOverlayActivity().catch(() => null);
      if (!alive || act === null) return;
      setActivity(act);
    };
    const timer = window.setInterval(() => void tick(), 250);
    void tick();
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, []);

  const stopStudy = async (q: StudyQueueSnapshot) => {
    setBusy(true);
    try {
      const next = await stopStudyQueue(q.uid, {
        course_id: q.course_id,
        class_id: q.class_id,
      });
      if (next !== null) {
        setQueues((prev) =>
          prev.map((item) =>
            item.course_id === next.course_id && item.class_id === next.class_id ? next : item,
          ),
        );
      }
    } finally {
      setBusy(false);
    }
  };

  /** 停止答题队列：worker 在当前题结束后收尾 */
  const stopAnswer = async (q: AnswerQueueSnapshot) => {
    setBusy(true);
    try {
      const next = await stopAnswerQueue(q.uid, {
        course_id: q.course_id,
        class_id: q.class_id,
      });
      if (next !== null) {
        setAnswers((prev) =>
          prev.map((item) =>
            item.course_id === next.course_id && item.class_id === next.class_id ? next : item,
          ),
        );
      }
    } finally {
      setBusy(false);
    }
  };

  /** 停止作业队列：worker 在题目之间收尾，已暂存的题保留 */
  const stopWork = async (q: WorkQueueSnapshot) => {
    setBusy(true);
    try {
      const next = await stopWorkQueue(q.uid, {
        course_id: q.course_id,
        class_id: q.class_id,
      });
      if (next !== null) {
        setWorks((prev) =>
          prev.map((item) =>
            item.course_id === next.course_id && item.class_id === next.class_id ? next : item,
          ),
        );
      }
    } finally {
      setBusy(false);
    }
  };

  /**
   * 停止博思作业队列
   *
   * 停止位在 worker 里逐题、上传前都会检查：停了不会提交半份作业，
   * 主观作业也不会把半成品传到平台。
   */
  const stopHomework = async (q: RenCaiYaHomeworkQueueSnapshot) => {
    setBusy(true);
    try {
      const next = await stopRenCaiYaHomeworkQueue(q.uid, q.activity_id);
      if (next !== null) {
        setHomeworks((prev) =>
          prev.map((item) => (item.activity_id === next.activity_id ? next : item)),
        );
      }
    } finally {
      setBusy(false);
    }
  };

  /** 停止人才呀刷课：worker 在当前章节收尾，已上报的进度保留（1s 轮询带回新快照） */
  const stopRcStudy = async (q: RenCaiYaStudyQueueSnapshot) => {
    setBusy(true);
    try {
      await stopRenCaiYaStudyQueue(q.uid, q.course_id);
    } finally {
      setBusy(false);
    }
  };

  /** 停止问卷作答：worker 在题目之间收尾，本轮不提交 */
  const stopSurvey = async (q: SurveyQueueSnapshot) => {
    setBusy(true);
    try {
      await stopSurveyQueue(q.uid, q.url);
    } finally {
      setBusy(false);
    }
  };

  /** 停止随堂练习：worker 在题目之间收尾，本轮不提交 */
  const stopQuiz = async (q: QuizQueueSnapshot) => {
    setBusy(true);
    try {
      await stopQuizQueue(q.uid, q.courseId, q.classId, q.activeId);
    } finally {
      setBusy(false);
    }
  };

  /** 停止网页答题：落取消标志，正在写回的题完整走完后退出 */
  const stopWeb = async () => {
    setWebStopping(true);
    try {
      await stopWebAnswer();
    } catch {
      setWebStopping(false);
    }
  };

  // 只展示「正在跑」或「跑了一半停下」的队列
  const active = queues.filter(
    (q) => q.running || (!q.finished && q.items.some((i) => i.status !== "done")),
  );
  const activeAnswers = answers.filter(
    (q) =>
      q.running ||
      (!q.finished && q.items.some((i) => i.status === "pending" || i.status === "running")),
  );
  const activeWorks = works.filter(
    (q) =>
      q.running ||
      (!q.finished &&
        q.items.some((i) => i.status === "pending" || i.status === "running")),
  );
  // 博思作业是一次性任务：只要还没收尾就一直挂在悬浮窗上
  const activeHomeworks = homeworks.filter(
    (q) => q.running || (!q.finished && q.status !== "done"),
  );
  // 人才呀刷课：在跑才挂卡（一次性任务，没有「跑了一半停下」的展示需求）
  const activeRcStudies = rcStudies.filter((q) => q.running || q.status === "running");
  // 问卷 / 随堂练习：在跑或已启动未收尾（用户主动停止的不再挂卡；
  // 随堂练习快照没有 stopped 字段，用「未提交」兜「已停未完」的展示）
  const activeSurveys = surveys.filter(
    (q) => q.running || (!q.finished && !q.stopped),
  );
  const activeQuizzes = quizzes.filter(
    (q) => q.running || (!q.finished && !q.submitted),
  );

  const liveCount =
    active.filter((q) => q.running).length +
    activeAnswers.filter((q) => q.running).length +
    activeWorks.filter((q) => q.running).length +
    activeHomeworks.filter((q) => q.running).length +
    activeRcStudies.filter((q) => q.running).length +
    activeSurveys.filter((q) => q.running).length +
    activeQuizzes.filter((q) => q.running).length +
    (webTask !== null ? 1 : 0);
  const nowSec = Math.floor(Date.now() / 1000);

  // 设计稿是一张卡对应一个任务：卡片解剖（顶部条/进度线/动作签/对话流/脚部按钮）
  // 完全按稿落地。多任务同时跑时，头部出现「i/N」切换签循环查看；
  // 排序即优先级：刷课（学习通/人才呀） > 章节答题 > 作业答题 > 问卷 > 随堂练习
  // > 博思作业 > 网页答题。
  const cards: CardVM[] = [];
  for (const q of active) {
    const current = q.current_index === null ? null : (q.items[q.current_index] ?? null);
    const interval = current?.report_interval || 60;
    const fresh =
      current !== null &&
      current.last_beat_at > 0 &&
      nowSec - current.last_beat_at <= 2 * interval + 10;
    const shown =
      current === null
        ? 0
        : q.running && current.status === "running" && fresh
          ? Math.min(
              current.duration,
              current.progress +
                Math.floor(Math.max(0, nowSec - current.last_beat_at) * q.speed),
            )
          : current.progress;
    const currentPct =
      current !== null && current.duration > 0
        ? Math.min(100, Math.round((shown / current.duration) * 100))
        : 0;
    const restLeft = q.rest_until === null ? null : Math.max(0, q.rest_until - nowSec);
    const stalled = current !== null && q.running && !fresh;
    let lead = "";
    let sub = "";
    let leadWarn = false;
    if (restLeft !== null) {
      lead = "休息中";
      sub = `倒计时 ${formatSec(restLeft)} 后自动继续`;
    } else if (stalled) {
      lead = `上报已停 ${Math.max(0, nowSec - (current?.last_beat_at ?? nowSec))}s`;
      leadWarn = true;
      sub = current === null ? "" : `进度停在 ${formatSec(shown)}，正在重试`;
    } else if (!q.running) {
      lead = q.finished ? "已完成" : (q.blocked_reason ?? "已停止");
      sub = current === null ? "" : `本段 ${formatSec(shown)} / ${formatSec(current.duration)}`;
    } else if (current === null || current.duration <= 0) {
      lead = "等待任务点";
      sub = "正在获取下一段视频";
    } else {
      lead = "正在播放";
      sub = `本段 ${formatSec(shown)} / ${formatSec(current.duration)}`;
    }
    const doneCount = q.items.filter((i) => i.status === "done").length;
    const history =
      (q.items.length > 0
        ? `已完成 ${doneCount} / ${q.items.length} 个任务点`
        : "正在获取课程任务点") +
      (current !== null && current.duration > 0
        ? ` · 剩余 ${formatSec(Math.max(0, current.duration - shown))}`
        : "");
    cards.push({
      key: `s-${q.course_id}-${q.class_id}`,
      kind: "study",
      title: "自动刷课",
      name: q.course_name,
      countNow: doneCount,
      countTotal: q.items.length,
      pct: currentPct,
      running: q.running,
      error: q.error ?? null,
      stopping: false,
      lead,
      leadWarn,
      sub,
      history,
      mini: q.items.length > 0 ? `刷课中 · ${done}/${q.items.length}` : "刷课中",
      stop: () => stopStudy(q),
    });
  }
  for (const q of activeRcStudies) {
    // 人才呀刷课复用学习通的「大字播报」卡：心跳 30 秒一条，
    // 以最近一次被接受的秒数为基准按倍速外推，窗口才不会看起来卡住
    const current = q.items.find((i) => i.status === "running") ?? null;
    const fresh =
      current !== null &&
      current.last_beat_at > 0 &&
      nowSec - current.last_beat_at <= 2 * 30 + 10;
    const shown =
      current === null
        ? 0
        : q.running && fresh
          ? Math.min(
              current.duration_secs,
              current.learned_secs +
                Math.floor(Math.max(0, nowSec - current.last_beat_at) * q.speed),
            )
          : current.learned_secs;
    const currentPct =
      current !== null && current.duration_secs > 0
        ? Math.min(100, Math.round((shown / current.duration_secs) * 100))
        : 0;
    let lead = "";
    let sub = "";
    let leadWarn = false;
    if (!q.running) {
      lead = q.status === "done" ? "已完成" : (q.error ?? "已停止");
      leadWarn = q.status === "failed";
      sub = current === null ? "" : `本段 ${formatSec(shown)} / ${formatSec(current.duration_secs)}`;
    } else if (current === null || current.duration_secs <= 0) {
      lead = "等待章节";
      sub = "正在获取下一节";
    } else {
      lead = "正在播放";
      sub = `本段 ${formatSec(shown)} / ${formatSec(current.duration_secs)}`;
    }
    const history =
      (q.total > 0 ? `已完成 ${q.done} / ${q.total} 节` : "正在获取章节清单") +
      (current !== null && current.duration_secs > 0
        ? ` · 剩余 ${formatSec(Math.max(0, current.duration_secs - shown))}`
        : "");
    cards.push({
      key: `r-${q.uid}-${q.course_id}`,
      kind: "study",
      title: "自动刷课",
      name: q.course_name,
      countNow: q.done,
      countTotal: q.total,
      pct: currentPct,
      running: q.running,
      error: q.error ?? null,
      stopping: false,
      lead,
      leadWarn,
      sub,
      history,
      mini: q.total > 0 ? `刷课中 · ${q.done}/${q.total}` : "刷课中",
      stop: () => stopRcStudy(q),
    });
  }
  for (const q of activeAnswers) {
    const current = q.current_index === null ? null : (q.items[q.current_index] ?? null);
    const answered = q.items.reduce((sum, item) => sum + item.answered, 0);
    const questions = q.items.reduce((sum, item) => sum + item.total, 0);
    const doneItems = q.items.filter((i) => i.status === "done").length;
    cards.push({
      key: `a-${q.course_id}-${q.class_id}`,
      kind: "answer",
      title: "答题助手",
      name: current?.title || current?.chapter_name || q.course_name,
      countNow: answered,
      countTotal: questions,
      pct: questions > 0 ? Math.round((answered / questions) * 100) : 0,
      running: q.running,
      error: q.error ?? null,
      stopping: false,
      lead: "",
      leadWarn: false,
      sub: current !== null && current.total > 0 ? `本题 ${current.answered} / ${current.total} 题` : "正在取题…",
      history: `已交卷 ${doneItems} / ${q.items.length} 份 · ${q.pace === "fast" ? "快速" : "拟人"}`,
      mini: `答题中 · ${answered}/${questions}`,
      stop: () => stopAnswer(q),
    });
  }
  for (const q of activeWorks) {
    const current = q.current_index === null ? null : (q.items[q.current_index] ?? null);
    const answered = q.items.reduce((sum, item) => sum + item.answered, 0);
    const questions = q.items.reduce((sum, item) => sum + item.questions, 0);
    const doneItems = q.items.filter((i) => i.status === "done").length;
    const submitted = q.items.length > 0 && q.items.every((item) => item.submitted);
    cards.push({
      key: `w-${q.course_id}-${q.class_id}`,
      kind: "work",
      title: "作业答题",
      name: current?.title || q.course_name,
      countNow: answered,
      countTotal: questions,
      pct: questions > 0 ? Math.round((answered / questions) * 100) : 0,
      running: q.running,
      error: q.error ?? null,
      stopping: q.stopping,
      lead: "",
      leadWarn: false,
      sub: questions > 0 ? `已答 ${answered} / ${questions} 题` : "正在取题…",
      history: `已完成 ${doneItems} / ${q.items.length} 份作业 · ${submitted ? "已提交" : "待提交"}`,
      mini: `作业 · ${answered}/${questions}`,
      stop: () => stopWork(q),
    });
  }
  for (const q of activeSurveys) {
    const submitted = q.submitted || q.already;
    cards.push({
      key: `v-${q.uid}-${q.url}`,
      kind: "answer",
      title: "问卷作答",
      name: q.courseName,
      countNow: q.answered,
      countTotal: q.total,
      pct: q.total > 0 ? Math.round((q.answered / q.total) * 100) : 0,
      running: q.running,
      error: q.error ?? null,
      stopping: false,
      lead: "",
      leadWarn: false,
      sub: q.total > 0 ? `已答 ${q.answered} / ${q.total} 题` : "正在取题…",
      history: submitted ? "已提交" : "待提交",
      mini: `问卷 · ${q.answered}/${q.total}`,
      stop: () => stopSurvey(q),
    });
  }
  for (const q of activeQuizzes) {
    cards.push({
      key: `q-${q.uid}-${q.courseId}-${q.classId}-${q.activeId}`,
      kind: "answer",
      title: "随堂练习",
      name: q.courseName,
      countNow: q.answered,
      countTotal: q.total,
      pct: q.total > 0 ? Math.round((q.answered / q.total) * 100) : 0,
      running: q.running,
      error: q.error ?? null,
      stopping: false,
      lead: "",
      leadWarn: false,
      sub: q.total > 0 ? `已答 ${q.answered} / ${q.total} 题` : "正在取题…",
      history: q.submitted || q.already ? "已提交" : "待提交",
      mini: `练习 · ${q.answered}/${q.total}`,
      stop: () => stopQuiz(q),
    });
  }
  if (webTask !== null) {
    // 网页答题不是队列：没有题数可数，主视觉就是对话流（模型逐题作答的输出）
    cards.push({
      key: "web-answer",
      kind: "answer",
      title: "网页答题",
      name: webTask.title,
      countNow: 0,
      countTotal: 0,
      pct: 0,
      running: true,
      error: null,
      stopping: webStopping,
      lead: "",
      leadWarn: false,
      sub: "按页面题目逐题作答，过程见下方对话流",
      history: "",
      mini: "网页答题中",
      stop: () => void stopWeb(),
    });
  }
  for (const q of activeHomeworks) {
    // 主观作业没有题目数，进度就是 worker 写下的阶段文案
    const stage = q.running
      ? q.stage || "准备中"
      : q.finished
        ? q.status === "failed"
          ? "失败"
          : q.status === "done"
            ? "已提交"
            : "已停止"
        : (q.error ?? "已暂停");
    cards.push({
      key: `h-${q.uid}-${q.activity_id}`,
      kind: "homework",
      title: "博思作业",
      name: q.homework_name || q.course_name,
      countNow: q.answered,
      countTotal: q.total,
      pct: q.total > 0 ? Math.round((q.answered / q.total) * 100) : 0,
      running: q.running,
      error: q.error ?? null,
      stopping: false,
      lead: "",
      leadWarn: false,
      sub: stage,
      history:
        q.files.length > 0
          ? `已上传 ${q.files.join("、")}`
          : q.ai_model || (q.total > 0 ? `已答 ${q.answered} / ${q.total}` : ""),
      mini: `作业 · ${q.answered}/${q.total}`,
      stop: () => stopHomework(q),
    });
  }
  const overlayPct = cards[0]?.pct ?? 0;
  // 当前展示的队列；队列收尾后数组变短，取模回落到仍在跑的那张
  const view = cards[cardIdx % Math.max(1, cards.length)] ?? cards[0];

  // 对话流只属于答题类；刷课卡不展示智能体正文。
  // 答题类一律渲染这一区块：它是卡片里唯一的 flex:1 元素，
  // 内容没到时也必须占位，否则底部按钮会上移、下半张卡空着（实测过的布局塌陷）。
  // 工具调用签按发生顺序嵌进对话流：顶部动作签只留安全/判断类离散事件
  const toolActs = activity.lines.filter((line) => TOOL_SIG.test(line.text));
  const agentActs = activity.lines
    .filter((line) => line.stream !== true && !TOOL_SIG.test(line.text))
    .slice(-3);
  let toolPillCursor = 0;
  const showAgent = view !== undefined && view.kind !== "study";

  // 强链接收口：任务全部结束。完成态盖过卡片，几秒后窗口自毁。
  if (done) {
    return (
      <div className="watch-float is-done">
        <div className="watch-done">
          <p className="watch-done-title">已全部完成</p>
          <p className="watch-done-sub">悬浮窗即将自动关闭</p>
        </div>
      </div>
    );
  }

  // 窗口刚建出、快照还没到：不画空卡，等下一轮轮询（≤1s）
  if (view === undefined) {
    return (
      <div className="watch-float">
        <div className="watch-done">
          <p className="watch-done-sub">正在同步任务状态…</p>
        </div>
      </div>
    );
  }

  if (mode === "edge") {
    // 贴边细条：安卓端 EdgeBarView 同款。整个 12×110 窗口就是一条细条，
    // 进度自下而上填充；双击或拖离边缘还原成贴边前的形态。
    return (
      <button
        className={`watch-edge${edgeSide < 0 ? " is-left" : " is-right"}`}
        onPointerDown={barPress}
        onClick={onEdgeClick}
        title={`${cards[0]?.mini ?? "任务进行中"} · 双击还原`}
        aria-label="还原悬浮窗"
      >
        <i style={{ height: `${overlayPct}%` }} aria-hidden="true" />
      </button>
    );
  }

  if (mode === "mini") {
    // 胶囊：整个 56px 窗口就是一枚进度环（与设计稿 mini 同源），
    // 悬停看文字详情，双击展开回卡片；整窗拖动，拖到屏幕边缘吸成细条。
    return (
      <button
        className={`watch-mini${liveCount > 0 ? " is-live" : ""}`}
        onPointerDown={barPress}
        onClick={onMiniClick}
        title={`${view.mini}${view.name ? ` · ${view.name}` : ""} · 双击展开`}
        aria-label="展开后台任务进度"
      >
        <span
          className="watch-mini-ring"
          style={{ "--pct": overlayPct } as CSSProperties}
          aria-hidden="true"
        />
      </button>
    );
  }

  return (
    <div className={`watch-float${view.running ? "" : " is-stopped"}`}>
      {/* 顶部条：脉冲点 + 类型 + 当前对象 + 已答/总数；按住即整窗拖动 */}
      <div className="watch-card-top" onPointerDown={dragFrom}>
        <span
          className={`watch-pulse${liveCount > 0 ? " live" : ""}`}
          aria-hidden="true"
        />
        <span className="watch-brand">{view.title}</span>
        <span className="watch-sep" aria-hidden="true">
          ·
        </span>
        <span className="watch-q">{view.name}</span>
        <span className="watch-count">
          <b>{view.countNow}</b>
          <span>/{view.countTotal > 0 ? view.countTotal : "—"}</span>
        </span>
        {cards.length > 1 && (
          <button
            className="watch-switch"
            onClick={() => setCardIdx((prev) => (prev + 1) % cards.length)}
            aria-label="切换到下一个任务"
          >
            {(cardIdx % cards.length) + 1}/{cards.length}
          </button>
        )}
      </div>

      {/* 发丝进度线：只做配角，1px 玉色 */}
      <div className="watch-bar" aria-hidden="true">
        <i style={{ width: `${view.pct}%` }} />
      </div>

      {/* 刷课没有智能体正文：大字播报承担主视觉 */}
      {view.kind === "study" && (
        <div className="watch-broadcast">
          <p className={view.leadWarn ? "watch-lead is-warn" : "watch-lead"}>{view.lead}</p>
          <p className="watch-lead-sub">{view.sub}</p>
          <p className="watch-history">{view.history}</p>
        </div>
      )}

      {showAgent && (
        <div className="watch-agent">
          {/* 最近动作签：与安卓那张卡共用同一份 lines 快照 */}
          {agentActs.length > 0 && (
            <div className="watch-agent-acts">
              {agentActs.map((line, index) => (
                <span
                  className={`watch-agent-act${line.kind === "ctrl" ? " is-ctrl" : ""}`}
                  key={`${line.at}-${index}`}
                >
                  {line.text}
                </span>
              ))}
            </div>
          )}
          <div className="watch-agent-head">
            <span className="watch-agent-badge">
              <i>答</i>
              做题智能体
            </span>
            <span className="watch-agent-meta">
              流式输出
            </span>
          </div>
          {/* 对话流：正文段落、思考、工具签按时间往下长，历史全部保留可向上翻阅。
              没有内容时也保留这块区域（左侧发丝线就是「待写的纸」），
              卡片高度固定，不能因为空就把底部按钮顶上来 */}
          <div className={`watch-stream-wrap${canUp ? " can-up" : ""}`}>
            <div className="watch-transcript" ref={streamRef} onScroll={onStreamScroll}>
              {activity.blocks.map((block, index) => {
                  // 工具参数：模型「决定做什么」的原文，等宽块
                  if (block.kind === "args") {
                    // 一次工具调用在对话流里的落点：胶囊抬头（工具名 + 耗时）+ 参数原文。
                    // 耗时按顺序从顶部搬来的签名里取；名字对不上就只显示工具名，
                    // 绝不把上一个工具的耗时贴到下一个工具上。
                    const act = toolActs[toolPillCursor];
                    if (act) toolPillCursor += 1;
                    const name = block.meta ?? "";
                    const pill = act && name && act.text.startsWith(`${name} `) ? act.text : name;
                    return (
                      <div className="watch-tool" key={index}>
                        <span className="watch-agent-act">{pill}</span>
                        <div className="watch-args">
                          <pre>{block.text}</pre>
                        </div>
                      </div>
                    );
                  }
                  // 工具回执：stdout 尾部 / 错误原因
                  if (block.kind === "result") {
                    return (
                      <div className="watch-result" key={index}>
                        <span className="watch-result-head">{block.meta}</span>
                        <pre>{block.text}</pre>
                      </div>
                    );
                  }
                  if (block.kind === "note") {
                    return (
                      <p className="watch-blk is-note" key={index}>
                        {block.text}
                      </p>
                    );
                  }
                  // 思考：灰底斜体，和正文分开；主控来源的段带「控」印
                  if (block.kind === "think") {
                    const isLast = index === activity.blocks.length - 1;
                    const shownText = isLast ? block.text.slice(0, typedCount) : block.text;
                    const growing = isLast
                      ? shownText.length < block.text.length
                      : block.stream === true;
                    return (
                      <p className={`watch-blk is-think${block.src === "ctrl" ? " is-ctrl" : ""}`} key={index}>
                        {block.src === "ctrl" && (
                          <span className="watch-ctrl-mark" aria-hidden="true">
                            控
                          </span>
                        )}
                        {shownText}
                        {growing && (
                          <span className="watch-caret is-think" aria-hidden="true" />
                        )}
                      </p>
                    );
                  }
                  const isLast = index === activity.blocks.length - 1;
                  const shownText = isLast ? block.text.slice(0, typedCount) : block.text;
                  const growing = isLast
                    ? shownText.length < block.text.length
                    : block.stream === true;
                  return (
                    <p className={`watch-blk${block.src === "ctrl" ? " is-ctrl" : ""}`} key={index}>
                      {block.src === "ctrl" && (
                        <span className="watch-ctrl-mark" aria-hidden="true">
                          控
                        </span>
                      )}
                      {shownText}
                      {growing && <span className="watch-caret" aria-hidden="true" />}
                    </p>
                  );
                })}
              </div>
              {!atBottom && (
                <button className="watch-jump" type="button" onClick={backToLatest}>
                  ↓ 回到最新
                </button>
              )}
            </div>
        </div>
      )}

      {/* 答题类：主视觉交给对话流；没有正文块时只留两行事实 */}
      {view.kind !== "study" && (
        <div className="watch-facts">
          {view.sub !== "" && <p className="watch-lead-sub">{view.sub}</p>}
          {view.history !== "" && <p className="watch-history">{view.history}</p>}
        </div>
      )}

      <span className="watch-stamp" aria-hidden="true">
        已停止
      </span>

      {/* 底部动作：缩小 / 停止，等宽两枚中间一条发丝线；朱砂只出现在停止 */}
      <div className="watch-card-foot">
        <button className="watch-btn" type="button" onClick={() => void applyMode("mini")}>
          缩小
        </button>
        <span className="watch-vline" aria-hidden="true" />
        <button
          className="watch-btn stop"
          type="button"
          disabled={busy || view.stopping || !view.running}
          onClick={() => void view.stop()}
        >
          {view.stopping ? "停止中…" : view.running ? "停止" : "已停止"}
        </button>
      </div>
    </div>
  );
}
