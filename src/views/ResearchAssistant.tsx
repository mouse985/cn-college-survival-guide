import { useEffect, useMemo, useRef, useState } from "react";
import type {
  ResearchEvent,
  ResearchSessionEvent,
  ResearchSessionMeta,
  ResearchSummary,
} from "../types";
import {
  clientDiag,
  researchApprove,
  researchAttach,
  researchChat,
  researchDeleteSession,
  researchGetSession,
  researchListSessions,
  researchPermissionGet,
  researchPermissionSet,
  researchPinSession,
  researchRenameSession,
  researchStop,
  researchUploadFile,
  researchWebNavigate,
  notifyNeedsSetup,
  parseNeedsSetup,
  textMentionsSetup,
} from "../api";
import type { ResearchUploadInfo } from "../api";
import { confirmDialog, alertDialog, promptDialog } from "../dialog";
import { getItem, setItem } from "../qqstore";
import ResearchFiles from "./ResearchFiles";
import ResearchEditor from "./ResearchEditor";
import ResearchDocs from "./ResearchDocs";
import ResearchBrowser from "./ResearchBrowser";
import ResearchPanelBrief from "./research/ResearchPanelBrief";
import ResearchPanel from "./research/ResearchPanel";
import KnowledgeGraphPage from "./research/KnowledgeGraphPage";
import ContextInsightsHost from "./research/ContextInsightsHost";
import type {
  ResearchCtxStats,
  ResearchNavigateOptions,
  ResearchPanelTarget,
  ResearchSessionView,
  ResearchTraceItemView,
  ResearchTurnView,
  ResearchViewKey,
} from "./research/types";
import "./research/knowledge.css";

interface Props {
  onBack: () => void;
}

/** 一次工具调用在过程轨迹里的一行 */
type TraceItem = ResearchTraceItemView;

/** 一个轮次 = 一次模型响应：叙述段（行动说明/小结/反思）+ 过程轨迹（默认折叠）+ 流式正文 */
type Turn = ResearchTurnView;

/** 上下文统计条（Context 事件） */
type CtxStats = ResearchCtxStats;

const WORKSPACE_NAV: Array<{ key: ResearchViewKey; label: string; ico: string }> = [
  { key: "chat", label: "对话主页", ico: "◫" },
  { key: "context", label: "上下文洞察", ico: "▤" },
  { key: "research", label: "科研面板", ico: "▱" },
  { key: "graph", label: "知识图谱", ico: "☍" },
];

const EXAMPLES = [
  "调研自启发式科研智能体的最新进展",
  "梳理 LLM 作为裁判（LLM-as-a-judge）的可信性问题",
  "检索图神经网络在推荐系统中的应用综述",
];

/** 等比布局：对话列的下限（窗口再小也保这么多，其余列按 fr 等比缩） */
const CHAT_MIN = 280;

/** 上次退出的界面状态（localStorage：会话 id / 工具区 / 面板视图 / 审批模式） */
function loadSavedUi(): {
  sid?: string;
  toolOpen?: boolean;
  toolTab?: "editor" | "docs" | "browser";
  toolWidth?: number;
  panelView?: string;
  perm?: number;
} {
  try {
    return JSON.parse(getItem("ra-ui") ?? "{}");
  } catch {
    return {};
  }
}

const TOOL_TABS = ["editor", "docs", "browser"] as const;

/** 项目沙箱：审批模式的按钮文案与说明（对齐工作台权限选择器） */
const PERM_OPTIONS = [
  { mode: 0, label: "手动审批", desc: "重要操作由你确认：联网、写笔记、执行代码逐次询问" },
  { mode: 1, label: "自动审批", desc: "由 AI 自审，仅执行代码时询问你" },
  { mode: 2, label: "完全访问", desc: "不经审批，直接在本机运行" },
] as const;

const FILE_TONES: Array<[string[], string, string]> = [
  [["pdf"], "PDF", "pdf"],
  [["doc", "docx", "rtf", "odt"], "DOC", "doc"],
  [["ppt", "pptx"], "PPT", "ppt"],
  [["xls", "xlsx", "csv"], "XLS", "xls"],
  [["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg"], "IMG", "img"],
  [["zip", "rar", "7z", "tar", "gz"], "ZIP", "zip"],
  [["md", "markdown", "txt"], "TXT", "txt"],
];

function fileId(f: File): string {
  return `${f.name}:${f.size}:${f.lastModified}`;
}

function fileBadge(name: string): { label: string; tone: string } {
  const idx = name.lastIndexOf(".");
  const ext = idx >= 0 ? name.slice(idx + 1).toLowerCase() : "";
  for (const [exts, label, tone] of FILE_TONES) {
    if (exts.includes(ext)) return { label, tone };
  }
  return { label: ext ? ext.slice(0, 4).toUpperCase() : "FILE", tone: "file" };
}

/** 会话按「置顶 / 今天 / 昨天 / 更早」分组 */
function groupSessions(sessions: ResearchSessionMeta[]): Array<[string, ResearchSessionMeta[]]> {
  const day0 = new Date();
  day0.setHours(0, 0, 0, 0);
  const today = day0.getTime() / 1000;
  const yesterday = today - 86400;
  const pinned = sessions.filter((s) => s.pinned);
  const rest = sessions.filter((s) => !s.pinned);
  const groups: Array<[string, ResearchSessionMeta[]]> = [];
  if (pinned.length > 0) groups.push(["置顶", pinned]);
  const t = rest.filter((s) => s.updated_at >= today);
  const y = rest.filter((s) => s.updated_at >= yesterday && s.updated_at < today);
  const older = rest.filter((s) => s.updated_at < yesterday);
  for (const [label, list] of [["今天", t], ["昨天", y], ["更早", older]] as const) {
    if (list.length > 0) groups.push([label, [...list]]);
  }
  return groups;
}

/**
 * 科研助手主对话页（设计稿 v2：三栏布局）。
 * 左：会话管理（新建 / 搜索 / 重命名 / 置顶 / 删除）；
 * 中：对话主区（trace 折叠 + 打字机流式 + 贴底 Composer + 上下文统计条）；
 * 右：研究面板（本会话独立的文献池 / 筛选 / 检索式）。
 * 上下文隔离：续聊时后端按 session_id 重建消息历史与文献池，会话之间互不可见。
 */
export default function ResearchAssistant({ onBack }: Props) {
  const savedUi = loadSavedUi();
  const [sessions, setSessions] = useState<ResearchSessionMeta[]>([]);
  const [activeId, setActiveId] = useState<string | null>(null);
  // 事件回调是发起对话那一刻的闭包，读不到后来的 state：当前会话 id 用 ref 传给事件处理
  const idRef = useRef<string | null>(null);
  /** 科研助手工作区视图：对话主页 / 上下文洞察 / 科研面板 / 知识图谱 */
  const [view, setView] = useState<ResearchViewKey>("chat");
  const [researchTarget, setResearchTarget] = useState<ResearchPanelTarget>("insight");
  const [focusDocId, setFocusDocId] = useState<string | null>(null);
  const [focusChunkId, setFocusChunkId] = useState<string | null>(null);
  const [graphFocusId, setGraphFocusId] = useState<string | null>(null);
  /** 右栏视图：科研面板 / 文件树（记住上次选择） */
  const [panelView, setPanelView] = useState<"panel" | "files">(
    savedUi.panelView === "files" ? "files" : "panel",
  );
  /** 文件树外部刷新键（编辑器保存后 +1） */
  const [fsRefresh, setFsRefresh] = useState(0);
  // ===== 中间工具区（编辑器 / 文档 / 浏览器；开合/页签/宽度记住上次状态） =====
  /** 折叠/展开：折叠后回到纯对话三栏 */
  const [toolOpen, setToolOpen] = useState(savedUi.toolOpen === true);
  const [toolTab, setToolTab] = useState<"editor" | "docs" | "browser">(
    savedUi.toolTab && (TOOL_TABS as readonly string[]).includes(savedUi.toolTab)
      ? savedUi.toolTab
      : "editor",
  );
  /** 工具区宽度（px） */
  const [toolWidth, setToolWidth] = useState(
    typeof savedUi.toolWidth === "number" ? Math.min(860, Math.max(220, savedUi.toolWidth)) : 520,
  );
  /** 窗口宽度（resize 跟踪：等比列宽按它计算） */
  const [winW, setWinW] = useState(window.innerWidth);
  /** 编辑器打开的文件页签 */
  const [editTabs, setEditTabs] = useState<{ rel: string; name: string }[]>([]);
  const [activeRel, setActiveRel] = useState<string | null>(null);
  /** 文档预览的 Markdown 文件 */
  const [docsRel, setDocsRel] = useState<string | null>(null);

  /** 文件树双击/右键「打开」：md/图片/PDF/Office/表格 → 文档预览，其余 → 编辑器 */
  const openWorkspaceFile = (rel: string, name: string) => {
    const ext = name.toLowerCase().includes(".") ? name.toLowerCase().split(".").pop()! : "";
    if (["md", "png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "pdf", "docx", "pptx", "xlsx", "xls", "csv", "tsv"].includes(ext)) {
      setDocsRel(rel);
      setToolOpen(true);
      setToolTab("docs");
      return;
    }
    setEditTabs((tabs) => (tabs.some((t) => t.rel === rel) ? tabs : [...tabs, { rel, name }]));
    setActiveRel(rel);
    setToolOpen(true);
    setToolTab("editor");
  };

  const closeEditTab = (rel: string) => {
    setEditTabs((tabs) => {
      const next = tabs.filter((t) => t.rel !== rel);
      setActiveRel((cur) => (cur === rel ? (next.length ? next[next.length - 1].rel : null) : cur));
      return next;
    });
  };

  /** Markdown 里的链接：不弹新窗口，切到工作台浏览器页签原地导航 */
  const openInWorkbenchBrowser = (url: string) => {
    setToolOpen(true);
    setToolTab("browser");
    void researchWebNavigate(url).catch(() => {});
  };

  /** 审批卡回填：允许/拒绝后立刻撤卡；后端通道被唤醒后继续循环 */
  const decideApproval = (allow: boolean) => {
    if (!approval) return;
    void researchApprove(approval.id, allow).catch(() => {});
    setApproval(null);
  };

  // 窗口宽度跟踪：等比列宽按它计算
  useEffect(() => {
    const on = () => setWinW(window.innerWidth);
    window.addEventListener("resize", on);
    return () => window.removeEventListener("resize", on);
  }, []);

  // ---------- 响应式铺满布局 ----------
  // 按窗口宽度实时分配左栏、对话、工具区、右栏：宽屏按比例放大右栏，窄窗口进入紧凑模式隐藏右栏并压缩左栏。
  const compact = winW < 980;
  const sideW = compact
    ? Math.round(Math.min(200, Math.max(168, winW * 0.25)))
    : Math.round(Math.min(264, Math.max(224, winW * 0.16)));
  const panelW = Math.round(Math.min(400, Math.max(260, winW * 0.24)));
  const availableForCols = Math.max(0, winW - sideW - (compact ? 0 : panelW));
  const toolMax = Math.max(200, availableForCols - (compact ? 220 : CHAT_MIN));
  const toolPx = toolOpen ? Math.round(Math.max(200, Math.min(toolWidth, Math.min(860, toolMax)))) : 0;
  const chatColumns = compact
    ? toolOpen
      ? `minmax(0, 1fr) ${toolPx}px`
      : "minmax(0, 1fr)"
    : toolOpen
      ? `minmax(${CHAT_MIN}px, 1fr) ${toolPx}px ${panelW}px`
      : `minmax(${CHAT_MIN}px, 1fr) ${panelW}px`;
  /** 工具区左边框拖拽调宽 */
  const dragRef = useRef<{ startX: number; startW: number } | null>(null);
  const startDrag = (e: React.MouseEvent) => {
    dragRef.current = { startX: e.clientX, startW: toolWidth };
    const move = (ev: MouseEvent) => {
      if (!dragRef.current) return;
      const w = dragRef.current.startW - (ev.clientX - dragRef.current.startX);
      setToolWidth(Math.min(Math.max(w, 220), 860));
    };
    const up = () => {
      dragRef.current = null;
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
    };
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
  };
  const [activeTitle, setActiveTitle] = useState<string>("");
  const [need, setNeed] = useState<string | null>(null);
  const [turns, setTurns] = useState<Turn[]>([]);
  const [summary, setSummary] = useState<string | null>(null);
  const [summaryData, setSummaryData] = useState<ResearchSummary | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [input, setInput] = useState("");
  const [running, setRunning] = useState(false);
  const [ctx, setCtx] = useState<CtxStats | null>(null);
  const [search, setSearch] = useState("");
  const [menuFor, setMenuFor] = useState<string | null>(null);
  const [showToBottom, setShowToBottom] = useState(false);
  // ===== 项目沙箱（Composer 上方工具条） =====
  /** 审批模式：0 手动 / 1 自动 / 2 完全访问（记住上次选择） */
  const [perm, setPerm] = useState<0 | 1 | 2>(
    savedUi.perm === 0 || savedUi.perm === 1 || savedUi.perm === 2 ? savedUi.perm : 2,
  );
  const [permMenu, setPermMenu] = useState(false);
  /** 当前等待审批的工具调用（后端串行执行，同时最多一个） */
  const [approval, setApproval] = useState<{ id: string; name: string; brief: string } | null>(null);

  // 打字机缓冲与滚动跟随
  const pending = useRef("");
  const typerRef = useRef<number | undefined>(undefined);
  const streamRef = useRef<HTMLDivElement | null>(null);
  const stick = useRef(true);
  const alive = useRef(true);

  const refreshSessions = () => {
    void researchListSessions()
      .then((s) => {
        if (alive.current) setSessions(s);
      })
      .catch(() => {});
  };

  useEffect(() => {
    alive.current = true;
    // 恢复上次退出的对话样式：按记录的会话 id 回放（列表拿到后自动打开）
    void researchListSessions()
      .then((s) => {
        if (!alive.current) return;
        setSessions(s);
        const meta = savedUi.sid ? s.find((m) => m.id === savedUi.sid) : undefined;
        if (meta) void openSession(meta);
      })
      .catch(() => {});
    // 沙箱模式：后端 Runtime 重启即重置，先把上次选择推回去；没记录时才以后端为准
    if (savedUi.perm === 0 || savedUi.perm === 1 || savedUi.perm === 2) {
      setPerm(savedUi.perm);
      void researchPermissionSet(savedUi.perm).catch(() => {});
    } else {
      void researchPermissionGet()
        .then((m) => setPerm((m === 0 || m === 1 || m === 2 ? m : 2) as 0 | 1 | 2))
        .catch(() => {});
    }
    return () => {
      alive.current = false;
      if (typerRef.current !== undefined) window.clearInterval(typerRef.current);
    };
  }, []);

  // 界面状态持久化：任何一项变化即落盘，下次进入还原退出前的对话样式
  useEffect(() => {
    setItem(
      "ra-ui",
      JSON.stringify({ sid: idRef.current, toolOpen, toolTab, toolWidth, panelView, perm }),
    );
  }, [activeId, toolOpen, toolTab, toolWidth, panelView, perm]);

  // 滚动跟随：用户上翻即停自动跟随，出现「回到最新」
  useEffect(() => {
    const el = streamRef.current;
    if (!el) return;
    const onScroll = () => {
      const gap = el.scrollHeight - el.scrollTop - el.clientHeight;
      setShowToBottom(gap > 120);
      stick.current = gap < 120;
    };
    el.addEventListener("scroll", onScroll);
    return () => el.removeEventListener("scroll", onScroll);
  }, [activeId === null && turns.length === 0]);

  const scrollBottom = () => {
    const el = streamRef.current;
    if (el) {
      el.scrollTop = el.scrollHeight;
      stick.current = true;
      setShowToBottom(false);
    }
  };

  useEffect(() => {
    if (stick.current) scrollBottom();
  }, [turns, summary, error, need]);

  // 从其他工作区切回对话页时，若原本贴底则重新贴到最新消息
  useEffect(() => {
    if (view === "chat" && stick.current) scrollBottom();
  }, [view]);

  // ---------- 打字机 ----------

  const startTyper = () => {
    if (typerRef.current !== undefined) return;
    typerRef.current = window.setInterval(() => {
      const buf = pending.current;
      if (buf.length === 0) {
        window.clearInterval(typerRef.current);
        typerRef.current = undefined;
        return;
      }
      const burst = Math.max(2, Math.min(12, Math.ceil(buf.length / 24)));
      const chunk = buf.slice(0, burst);
      pending.current = buf.slice(burst);
      setTurns((prev) => {
        if (prev.length === 0) return prev;
        const last = prev[prev.length - 1];
        return [...prev.slice(0, -1), { ...last, text: last.text + chunk }];
      });
    }, 25);
  };

  /** 打断打字机，剩余缓冲立即落到当前轮次正文 */
  const flushTyper = () => {
    if (typerRef.current !== undefined) {
      window.clearInterval(typerRef.current);
      typerRef.current = undefined;
    }
    const rest = pending.current;
    pending.current = "";
    if (rest.length === 0) return;
    setTurns((prev) => {
      if (prev.length === 0) return prev;
      const last = prev[prev.length - 1];
      return [...prev.slice(0, -1), { ...last, text: last.text + rest }];
    });
  };

  // ---------- 事件流 ----------

  const onEvent = (ev: ResearchEvent) => {
    if (!alive.current) return;
    switch (ev.type) {
      case "Round":
        flushTyper();
        setTurns((prev) => [...prev, { round: ev.round, notes: [], trace: [], text: "", open: false }]);
        // 第 1 轮时 meta.json 已落盘：立刻刷新侧栏，运行中的会话也能出现在列表里
        if (ev.round === 1) refreshSessions();
        break;
      case "Context":
        setCtx({
          round: ev.round,
          stage: ev.stage,
          tool_calls: ev.tool_calls,
          tokens_est: ev.tokens_est,
          budget_tokens: ev.budget_tokens,
          model_context_window: ev.model_context_window,
          compressed: ev.compressed,
        });
        break;
      case "Token":
        pending.current += ev.text;
        startTyper();
        break;
      case "Attached":
        flushTyper();
        setRunning(true);
        if (ev.streaming) {
          setTurns((prev) => {
            const last = prev[prev.length - 1];
            if (last && last.round === ev.round) {
              return [...prev.slice(0, -1), { ...last, text: last.text + ev.streaming }];
            }
            return [...prev, { round: ev.round, notes: [], trace: [], text: ev.streaming, open: false }];
          });
        }
        break;
      case "Note":
        // 模型的行动说明/阶段小结/反思：归属当前轮次，显示在轨迹上方
        flushTyper();
        setTurns((prev) => {
          if (prev.length === 0) return prev;
          const last = prev[prev.length - 1];
          return [...prev.slice(0, -1), { ...last, notes: [...last.notes, ev.text] }];
        });
        break;
      case "ToolCall":
        // 工具开始执行：先立一张「执行中」卡片（长工具如取全文可达 1~2 分钟）
        flushTyper();
        setTurns((prev) => {
          if (prev.length === 0) return prev;
          const last = prev[prev.length - 1];
          const item: TraceItem = { name: ev.name, brief: ev.brief, ok: false, running: true };
          return [...prev.slice(0, -1), { ...last, trace: [...last.trace, item] }];
        });
        break;
      case "ToolResult":
        flushTyper();
        setTurns((prev) => {
          if (prev.length === 0) return prev;
          const last = prev[prev.length - 1];
          // 配对最近的同工具「执行中」条目转为完成态；没有则追加（旧会话回放兼容）
          const ri = [...last.trace].reverse().findIndex((it) => it.running && it.name === ev.name);
          const trace: TraceItem[] =
            ri >= 0
              ? last.trace.map((it, i) =>
                  i === last.trace.length - 1 - ri ? { name: it.name, brief: ev.brief, ok: ev.ok } : it,
                )
              : [...last.trace, { name: ev.name, brief: ev.brief, ok: ev.ok }];
          return [...prev.slice(0, -1), { ...last, trace }];
        });
        break;
      case "Approval":
        // 沙箱拦截：弹审批卡，等用户放行（后端在此期间挂起该工具）
        setApproval({ id: ev.id, name: ev.name, brief: ev.brief });
        break;
      case "Citations":
        flushTyper();
        setTurns((prev) => {
          if (prev.length === 0) return prev;
          const last = prev[prev.length - 1];
          const item: TraceItem = { name: "cite_fetch", brief: `${ev.references.length} 条`, ok: true };
          return [...prev.slice(0, -1), { ...last, trace: [...last.trace, item] }];
        });
        break;
      case "Key":
        break;
      case "Done":
        flushTyper();
        setRunning(false);
        setApproval(null);
        setSummary(formatSummary(ev.summary));
        setSummaryData(ev.summary);
        refreshSessions();
        break;
      case "Error":
        clientDiag("research-ui", `event Error session=${idRef.current ?? "-"} msg=${ev.message}`);
        flushTyper();
        setRunning(false);
        setApproval(null);
        setError(ev.message);
        // 工具失败文案里带配置缺失语义时，主动弹「配置 API」引导卡
        if (textMentionsSetup(ev.message)) {
          notifyNeedsSetup("research", ev.message);
        }
        break;
    }
  };

  const start = (text: string, files: ResearchUploadInfo[] = [], forcedId?: string) => {
    const t = text.trim();
    if (running || (!t && files.length === 0)) return;
    const backup = { need, turns, summary, summaryData, activeTitle };
    const targetSession = forcedId ?? activeId;
    setRunning(true);
    setNeed(t);
    setSummary(null);
    setSummaryData(null);
    setError(null);
    setCtx(null);
    setTurns([]);
    pending.current = "";
    void researchChat(t, targetSession, files, onEvent)
      .then((id) => {
        if (!alive.current) return;
        idRef.current = id;
        setActiveId(id);
        if (!activeTitle) setActiveTitle(t.length > 40 ? `${t.slice(0, 40)}…` : t);
      })
      .catch((e) => {
        const alreadyRunning = String(e).includes("已在运行中");
        if (alreadyRunning && targetSession) {
          setNeed(backup.need);
          setTurns(backup.turns);
          setSummary(backup.summary);
          setSummaryData(backup.summaryData);
          setActiveTitle(backup.activeTitle);
          setRunning(true);
          setError(null);
          idRef.current = targetSession;
          setActiveId(targetSession);
          void researchAttach(targetSession, onEvent)
            .then((info) => {
              if (alive.current) setRunning(info.running);
            })
            .catch(() => {
              if (alive.current) setRunning(false);
            });
          return;
        }
        setRunning(false);
        const setup = parseNeedsSetup(e);
        if (setup) {
          // 配置缺失：弹全局「配置 API」引导卡（按钮跳科研配置页），错误区同样提示
          notifyNeedsSetup(setup.agent, setup.message);
          if (alive.current) setError(setup.message);
          return;
        }
        clientDiag("research-ui", `chat error session=${targetSession ?? activeId ?? "-"} err=${String(e)}`);
        if (alive.current) setError(String(e));
      });
  };

  const stop = () => {
    setApproval(null);
    if (activeId) void researchStop(activeId).catch(() => {});
  };

  // ---------- 文件上传（豆包式输入：附件 + 拖拽，落盘 workspace/uploads 并解析） ----------

  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const [pendingFiles, setPendingFiles] = useState<File[]>([]);
  const [uploading, setUploading] = useState(false);
  /** 仅上传还没发送成功期间复用同一个会话 id：上传失败重试不再堆积空目录；
   *  发送成功后 activeId 接管，newSession 时清空 */
  const pendingSessionRef = useRef<string | null>(null);
  const cancelledUploadsRef = useRef<Set<string>>(new Set());

  const addFiles = (list: FileList | null) => {
    if (!list || list.length === 0) return;
    setPendingFiles((cur) => [...cur, ...Array.from(list)]);
  };

  const removePendingFile = (file: File) => {
    cancelledUploadsRef.current.add(fileId(file));
    setPendingFiles((cur) => cur.filter((item) => fileId(item) !== fileId(file)));
  };

  /** 文件 → base64（去掉 data: 前缀） */
  const fileToBase64 = (f: File) =>
    new Promise<string>((resolve, reject) => {
      const r = new FileReader();
      r.onload = () => {
        const s = String(r.result);
        resolve(s.slice(s.indexOf("base64,") + 7));
      };
      r.onerror = () => reject(new Error(`读取 ${f.name} 失败`));
      r.readAsDataURL(f);
    });

  /** 发送 = 先逐个上传（落盘 + 解析），全部成功才启动会话；失败如实报错中止。
   *  仅上传附件不带文字也算发送（豆包式体验）：前端补默认研究指令，
   *  后端 build_user_message 有同口径兜底。新会话 id 在前端先生成（uuid 符合
   *  后端 validate_id），上传与开跑共用；后端按「有无历史」判定新建/续聊。 */
  const send = () => {
    const t = input.trim();
    if (running) return;
    if (!t && pendingFiles.length === 0) return;
    const targetId = activeId ?? (pendingSessionRef.current ??= crypto.randomUUID());
    const text =
      t ||
      "（用户只上传了附件，没有输入文字说明。）请先读取并分析上传文件的内容，简要说明它是什么、包含什么，再提出可行的研究计划并开始执行。";
    if (pendingFiles.length === 0) {
      setInput("");
      start(text, [], targetId);
      return;
    }
    setUploading(true);
    cancelledUploadsRef.current.clear();
    void (async () => {
      const infos: ResearchUploadInfo[] = [];
      const failures: string[] = [];
      const files = pendingFiles;
      let liveCount = 0;
      for (const f of files) {
        const id = fileId(f);
        if (cancelledUploadsRef.current.has(id)) continue;
        liveCount += 1;
        try {
          const b64 = await fileToBase64(f);
          if (cancelledUploadsRef.current.has(id)) {
            liveCount -= 1;
            continue;
          }
          const info = await researchUploadFile(targetId, f.name, b64);
          if (cancelledUploadsRef.current.has(id)) {
            liveCount -= 1;
            continue;
          }
          infos.push(info);
        } catch (e) {
          if (cancelledUploadsRef.current.has(id)) {
            liveCount -= 1;
            continue;
          }
          failures.push(`${f.name}: ${String(e)}`);
        }
      }
      setUploading(false);
      setPendingFiles((cur) => cur.filter((f) => !cancelledUploadsRef.current.has(fileId(f))));
      cancelledUploadsRef.current.clear();
      if (!t && liveCount === 0) return;
      if (failures.length > 0) {
        setError(`上传失败（已中止发送）：\n${failures.join("\n")}`);
        return;
      }
      setPendingFiles([]);
      setInput("");
      setFsRefresh((n) => n + 1);
      start(text, infos, targetId);
    })();
  };

  // ---------- 会话管理 ----------

  const newSession = () => {
    if (running) return;
    setActiveId(null);
    pendingSessionRef.current = null;
    setActiveTitle("");
    setNeed(null);
    setTurns([]);
    setSummary(null);
    setSummaryData(null);
    setError(null);
    setCtx(null);
    idRef.current = null;
    stick.current = true;
  };

  /** 回放：meta 开新需求，tool 进当前轮的轨迹，answer 是该轮正文 */
  const openSession = async (meta: ResearchSessionMeta) => {
    if (running) return;
    clientDiag("research-ui", `switch session ${idRef.current ?? "-"} -> ${meta.id}`);
    try {
      const events: ResearchSessionEvent[] = await researchGetSession(meta.id);
      const restored: Turn[] = [];
      let cur: Turn | null = null;
      let roundNo = 0;
      let needText: string | null = null;
      let sum: string | null = null;
      let sumData: ResearchSummary | null = null;
      const pushTurn = () => {
        if (cur) restored.push(cur);
      };
      for (const ev of events) {
        switch (ev.t) {
          case "meta":
            pushTurn();
            cur = null;
            needText = ev.need ?? needText;
            break;
          case "tool": {
            if (!cur) {
              roundNo += 1;
              cur = { round: roundNo, notes: [], trace: [], text: "", open: false };
            }
            cur.trace.push({ name: ev.name ?? "", brief: briefOf(ev.result), ok: isOk(ev.result) });
            break;
          }
          case "note": {
            if (!cur) {
              roundNo += 1;
              cur = { round: roundNo, notes: [], trace: [], text: "", open: false };
            }
            if (ev.text) cur.notes.push(ev.text);
            break;
          }
          case "answer": {
            if (!cur) {
              roundNo += 1;
              cur = { round: roundNo, notes: [], trace: [], text: "", open: false };
            }
            cur.text += (cur.text ? "\n\n" : "") + (ev.text ?? "");
            pushTurn();
            cur = null;
            break;
          }
          case "notice":
            break;
          case "done":
            if (ev.summary) {
              sum = formatSummary(ev.summary);
              sumData = ev.summary;
            }
            break;
        }
      }
      pushTurn();
      idRef.current = meta.id;
      setActiveId(meta.id);
      setActiveTitle(meta.title);
      setNeed(needText);
      setTurns(restored);
      setSummary(sum);
      setSummaryData(sumData);
      setError(null);
      setCtx(null);
      stick.current = true;
      try {
        const info = await researchAttach(meta.id, onEvent);
        if (alive.current) setRunning(info.running);
      } catch (attachErr) {
        clientDiag("research-ui", `attach fail session=${meta.id} err=${String(attachErr)}`);
      }
    } catch (e) {
      clientDiag("research-ui", `open session fail session=${meta.id} err=${String(e)}`);
      void alertDialog({ message: String(e) });
    }
  };

  const renameSession = (meta: ResearchSessionMeta) => {
    void promptDialog({ title: "重命名会话", value: meta.title }).then((title) => {
      if (title === null) return;
      const t = title.trim();
      if (!t) return;
      void researchRenameSession(meta.id, t)
        .then(() => {
          refreshSessions();
          if (meta.id === activeId) setActiveTitle(t);
        })
        .catch((e) => void alertDialog({ message: String(e) }));
    });
  };

  const togglePin = (meta: ResearchSessionMeta) => {
    void researchPinSession(meta.id, !meta.pinned)
      .then(refreshSessions)
      .catch((e) => void alertDialog({ message: String(e) }));
  };

  const removeSession = (meta: ResearchSessionMeta) => {
    void confirmDialog({
      title: "删除会话",
      message: `删除会话「${meta.title}」？\n其消息历史、文献池、工作区文件、全文快照与独立知识库将一并删除，且不可恢复。`,
      confirmText: "删除",
      danger: true,
    }).then((ok) => {
      if (!ok) return;
      void researchDeleteSession(meta.id)
        .then(() => {
          refreshSessions();
          if (meta.id === activeId) newSession();
        })
        .catch((e) => void alertDialog({ message: String(e) }));
    });
  };

  // ---------- 工作区导航与面板数据 ----------

  const goView = (key: ResearchViewKey) => {
    setView(key);
    if (key === "research") {
      setResearchTarget("insight");
      setFocusDocId(null);
      setFocusChunkId(null);
    }
    if (key === "graph") setGraphFocusId(null);
  };

  const navigate = (next: ResearchViewKey, opts?: ResearchNavigateOptions) => {
    setView(next);
    if (opts?.researchTarget) {
      setResearchTarget(opts.researchTarget);
      if (opts.researchTarget === "insight") {
        setFocusDocId(null);
        setFocusChunkId(null);
      } else if (!("docId" in opts)) {
        setFocusDocId(null);
        setFocusChunkId(null);
      }
    }
    if (opts && "docId" in opts) {
      setFocusDocId(opts.docId ?? null);
      if (!("chunkId" in opts)) setFocusChunkId(null);
    }
    if (opts && "chunkId" in opts) setFocusChunkId(opts.chunkId ?? null);
    if (next === "graph" && !(opts && "graphNodeId" in opts)) setGraphFocusId(null);
    if (opts && "graphNodeId" in opts) setGraphFocusId(opts.graphNodeId ?? null);
  };

  const sessionView: ResearchSessionView = useMemo(
    () => ({
      sessionId: activeId,
      title: activeTitle || (need ? (need.length > 40 ? `${need.slice(0, 40)}…` : need) : ""),
      need,
      turns,
      summary,
      summaryData,
      error,
      running,
      ctx,
    }),
    [activeId, activeTitle, need, turns, summary, summaryData, error, running, ctx],
  );

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return sessions;
    return sessions.filter((s) => s.title.toLowerCase().includes(q));
  }, [sessions, search]);

  const empty = need === null && turns.length === 0;
  const ctxBudget = ctx?.budget_tokens || 24000;
  const ctxPct = ctx ? Math.min(100, Math.round((ctx.tokens_est / ctxBudget) * 100)) : 0;

  return (
    <div
      className="page ra-page ra-shell"
      style={{ "--ra-side-w": `${sideW}px` } as React.CSSProperties}
    >
      {/* ===== 左栏：工作区导航 + 会话管理 ===== */}
      <aside className="ra-side">
        <div className="ra-side-head">
          <button className="ra-back" onClick={onBack} aria-label="返回智能体列表">
            ‹
          </button>
          <div className="ra-brand-mark">研</div>
          <div className="ra-brand-name">科研助手</div>
        </div>
        <div className="ra-nav">
          <div className="ra-nav-label">工作区</div>
          {WORKSPACE_NAV.map((item) => (
            <button
              type="button"
              key={item.key}
              className={`ra-nav-btn ${view === item.key ? "on" : ""}`}
              onClick={() => goView(item.key)}
            >
              <span className="ra-nav-ico">{item.ico}</span>
              {item.label}
              {item.key === "chat" && running && <span className="ra-nav-badge">运行中</span>}
            </button>
          ))}
          <div className="ra-nav-sep" />
        </div>
        <button type="button" className="ra-btn-new" onClick={newSession} disabled={running}>
          <span className="ra-plus">＋</span>新建会话
        </button>
        <div className="ra-side-search">
          <input
            placeholder="搜索会话"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
          />
        </div>
        <div className="ra-sessions">
          {filtered.length === 0 && <div className="ra-side-empty">还没有会话</div>}
          {groupSessions(filtered).map(([label, list]) => (
            <div key={label}>
              <div className="ra-group-label">{label}</div>
              {list.map((s) => (
                <div
                  key={s.id}
                  className={`ra-session ${s.id === activeId ? "active" : ""}`}
                  role="button"
                  tabIndex={0}
                  onClick={() => void openSession(s)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") void openSession(s);
                  }}
                >
                  <span className="ra-s-main">
                    <span className="ra-s-title">{s.title}</span>
                    <span className="ra-s-meta">
                      {new Date(s.updated_at * 1000).toLocaleDateString()}
                    </span>
                  </span>
                  <button
                    type="button"
                    className="ra-s-more"
                    aria-label="会话操作"
                    onClick={(e) => {
                      e.stopPropagation();
                      setMenuFor(menuFor === s.id ? null : s.id);
                    }}
                  >
                    ⋯
                  </button>
                  {menuFor === s.id && (
                    <div className="ra-s-menu" onClick={(e) => e.stopPropagation()}>
                      <button type="button" onClick={() => { setMenuFor(null); renameSession(s); }}>
                        重命名
                      </button>
                      <button type="button" onClick={() => { setMenuFor(null); togglePin(s); }}>
                        {s.pinned ? "取消置顶" : "置顶"}
                      </button>
                      <button
                        type="button"
                        className="ra-danger"
                        onClick={() => { setMenuFor(null); removeSession(s); }}
                      >
                        删除
                      </button>
                    </div>
                  )}
                </div>
              ))}
            </div>
          ))}
        </div>
        <div className="ra-side-foot">每个会话的上下文与文献池彼此独立</div>
      </aside>

      {/* 工作区：对话页保持挂载只隐藏，切页不打断正在运行的会话流 */}
      <div className="ra-workspace">
      <div
        className={`ra-chat-view${compact ? " compact" : ""}`}
        style={{
          display: view === "chat" ? "grid" : "none",
          gridTemplateColumns: chatColumns,
        }}
      >
      {/* ===== 中栏：对话主区 ===== */}
      <main className="ra-main">
        <div className="ra-main-head">
          <div className={`ra-main-title ${empty ? "is-empty" : ""}`}>
            {empty ? "新建会话" : activeTitle || "…"}
          </div>
          {!empty && <span className="ra-iso">◈ 上下文隔离</span>}
          <div className="ra-spacer" />
          <button type="button" className="ra-head-chip" onClick={() => navigate("context")}>
            上下文洞察 ↗
          </button>
          <button
            type="button"
            className="ra-head-chip"
            onClick={() => navigate("research", { researchTarget: "insight" })}
          >
            科研面板 ↗
          </button>
          <button type="button" className="ra-head-chip" onClick={() => navigate("graph")}>
            图谱 ↗
          </button>
          {running && (
            <button type="button" className="ra-stop-btn" onClick={stop}>
              ■ 停止
            </button>
          )}
        </div>

        <div className="ra-stream-wrap">
          <div className="ra-stream" ref={streamRef}>
            <div className="ra-col">
              {empty ? (
                <div className="ra-welcome">
                  <h2>从一个研究问题开始</h2>
                  <p>
                    智能体会规划检索式、跨五大学术源检索、沿引文网络扩展并逐条筛选，
                    用 Lean 与 Python 验证结论。
                  </p>
                  <div className="ra-chips">
                    {EXAMPLES.map((ex) => (
                      <button key={ex} type="button" className="ra-chip" onClick={() => start(ex)}>
                        {ex}
                      </button>
                    ))}
                  </div>
                </div>
              ) : (
                <>
                  {need !== null && (
                    <div className="ra-msg-user">
                      <div className="ra-u-bubble">
                        <span className="ra-u-tag">研究需求</span>
                        {need}
                      </div>
                    </div>
                  )}
                  {turns.length > 0 && (
                    /* 一次需求（用户未插话）的全部轮次共享一张助手卡片：
                       头像与名称只出现一次，轮次是卡内小节 */
                    <div className="ra-msg-ai">
                      <div className="ra-a-head">
                        <div className="ra-a-avatar">研</div>
                        <div className="ra-a-name">科研助手</div>
                      </div>
                      {turns.map((t, i) => (
                        <div className={`ra-turn ${i === 0 ? "first" : ""}`} key={i}>
                          <button
                            type="button"
                            className={`ra-trace-toggle ${t.open ? "open" : ""}`}
                            onClick={() =>
                              setTurns((prev) =>
                                prev.map((x, xi) => (xi === i ? { ...x, open: !x.open } : x))
                              )
                            }
                          >
                            <span className="ra-caret">›</span>
                            <span className="ra-turn-no">第 {t.round} 轮</span>
                            {t.trace.length > 0 && (
                              <span className="ra-turn-count">{t.trace.length} 次工具调用</span>
                            )}
                          </button>
                          {/* 行动说明 / 阶段小结 / 反思：不折叠，始终可见 */}
                          {t.notes.map((n, ni) => (
                            <div className="ra-note" key={`n${ni}`}>
                              {n.split("\n").map((line, li) => (
                                <p key={li}>{line}</p>
                              ))}
                            </div>
                          ))}
                          {t.open && (
                            <div className="ra-trace">
                              <div className="ra-trace-line">
                                {t.trace.map((it, ti) => (
                                  <div
                                    className={`ra-trace-item ${it.running ? "running" : it.ok ? "" : "fail"}`}
                                    key={ti}
                                  >
                                    <span className="ra-tn">{it.name}</span>
                                    <span className="ra-tb">{it.brief}</span>
                                  </div>
                                ))}
                              </div>
                            </div>
                          )}
                          {t.text && (
                            <div className="ra-a-body">
                              {t.text.split("\n").map((line, li) => (
                                <p key={li}>
                                  {line}
                                  {li === t.text.split("\n").length - 1 &&
                                    i === turns.length - 1 &&
                                    running && <span className="ra-cursor" />}
                                </p>
                              ))}
                            </div>
                          )}
                        </div>
                      ))}
                      {summary !== null && (
                        <div className="ra-summary">
                          <p className="ra-summary-title">研究收工</p>
                          <pre className="ra-summary-pre">{summary}</pre>
                        </div>
                      )}
                      {error !== null && <div className="ra-error">{error}</div>}
                    </div>
                  )}
                </>
              )}
            </div>
          </div>
          {showToBottom && !empty && (
            <button type="button" className="ra-to-bottom" onClick={scrollBottom}>
              ↓ 回到最新
            </button>
          )}
        </div>

        {/* ===== Composer（悬浮在回答内容之上） ===== */}
        <div className={`ra-composer-wrap ${pendingFiles.length > 0 ? "has-files" : ""}`}>
          {approval && (
            <div className="ra-approve">
              <div className="ra-approve-head">
                <svg viewBox="0 0 24 24" width="15" height="15" aria-hidden="true">
                  <path d="M12 2 4 5.5v5.6c0 4.9 3.4 9.4 8 10.9 4.6-1.5 8-6 8-10.9V5.5L12 2z" fill="none" stroke="currentColor" strokeWidth="1.8" />
                </svg>
                沙箱审批 · 科研助手请求执行 <b>{approval.name}</b>
              </div>
              <div className="ra-approve-brief">{approval.brief}</div>
              <div className="ra-approve-btns">
                <button type="button" onClick={() => decideApproval(false)}>
                  拒绝
                </button>
                <button type="button" className="ok" onClick={() => decideApproval(true)}>
                  允许
                </button>
              </div>
            </div>
          )}
          <div className="ra-composer" onDragOver={(e) => e.preventDefault()} onDrop={(e) => { e.preventDefault(); addFiles(e.dataTransfer.files); }}>
            {pendingFiles.length > 0 && (
              <div className="ra-attach-list">
                {pendingFiles.map((f) => {
                  const badge = fileBadge(f.name);
                  return (
                    <div
                      key={fileId(f)}
                      className={`ra-file-tile tone-${badge.tone}`}
                      title={`${f.name} · ${(f.size / 1024).toFixed(1)} KB`}
                    >
                      <div className="ra-file-paper">
                        <span className="ra-file-fold" />
                        <span className="ra-file-lines" aria-hidden="true">
                          <i />
                          <i />
                          <i />
                        </span>
                        <span className="ra-file-ext">{badge.label}</span>
                      </div>
                      <span className="ra-file-name">{f.name}</span>
                      <button
                        type="button"
                        className="ra-file-x"
                        aria-label={`取消上传 ${f.name}`}
                        title="取消上传本文件"
                        onClick={(e) => {
                          e.stopPropagation();
                          removePendingFile(f);
                        }}
                      >
                        ×
                      </button>
                    </div>
                  );
                })}
              </div>
            )}
            <textarea
              placeholder={running ? "智能体正在检索…" : activeId ? "继续追问，或提出新的研究需求" : "描述你的研究问题或课题（可拖入文件）"}
              value={input}
              rows={2}
              disabled={running || uploading}
              onChange={(e) => setInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.shiftKey) {
                  e.preventDefault();
                  send();
                }
              }}
            />
            <div className="ra-composer-row">
              <button
                type="button"
                className="ra-cbar-attach"
                title="添加文件：PDF / Word / PPT / xlsx / MD / TXT / 压缩包 / 图片（也可直接拖入输入框）"
                onClick={() => fileInputRef.current?.click()}
                disabled={running || uploading}
              >
                <svg viewBox="0 0 24 24" width="14" height="14" aria-hidden="true">
                  <path d="M12 5v14M5 12h14" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" />
                </svg>
                <span>添加文件</span>
              </button>
              <input
                ref={fileInputRef}
                type="file"
                multiple
                hidden
                onChange={(e) => {
                  addFiles(e.target.files);
                  e.target.value = "";
                }}
              />
              {uploading && <span className="ra-hint">上传解析中…</span>}
              <div className="ra-cbar-perm">
                <button
                  type="button"
                  className={`ra-cbar-btn ra-cbar-perm-btn perm-${perm}`}
                  onClick={() => setPermMenu((v) => !v)}
                  title="项目沙箱：选择工具执行的审批级别"
                >
                  <svg viewBox="0 0 24 24" width="13" height="13" aria-hidden="true">
                    <path d="M12 2 4 5.5v5.6c0 4.9 3.4 9.4 8 10.9 4.6-1.5 8-6 8-10.9V5.5L12 2z" fill="none" stroke="currentColor" strokeWidth="2" />
                  </svg>
                  {PERM_OPTIONS[perm].label}
                  <svg className="chev" viewBox="0 0 24 24" width="11" height="11" aria-hidden="true">
                    <path d="m6 9 6 6 6-6" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" />
                  </svg>
                </button>
                {permMenu && (
                  <>
                    <div className="ra-cbar-backdrop" onClick={() => setPermMenu(false)} />
                    <div className="ra-cbar-menu">
                      {PERM_OPTIONS.map((o) => (
                        <button
                          key={o.mode}
                          type="button"
                          className={perm === o.mode ? "on" : ""}
                          onClick={() => {
                            setPerm(o.mode);
                            setPermMenu(false);
                            void researchPermissionSet(o.mode).catch(() => {});
                          }}
                        >
                          <b>
                            {o.label}
                            {perm === o.mode && <i className="check">✓</i>}
                          </b>
                          <span>{o.desc}</span>
                        </button>
                      ))}
                    </div>
                  </>
                )}
              </div>
              <span className="ra-hint">
                <kbd>Enter</kbd> 发送 · <kbd>Shift</kbd>+<kbd>Enter</kbd> 换行
              </span>
              <button
                type="button"
                className={`ra-send ${running ? "stop" : ""}`}
                disabled={uploading || (!running && !input.trim() && pendingFiles.length === 0)}
                onClick={() => {
                  if (running) stop();
                  else send();
                }}
                title={running ? "停止本次运行" : "发送"}
                aria-label={running ? "停止本次运行" : "发送"}
              >
                {running ? (
                  <svg viewBox="0 0 24 24" width="14" height="14" aria-hidden="true">
                    <rect x="7" y="7" width="10" height="10" rx="2" fill="currentColor" />
                  </svg>
                ) : (
                  <svg viewBox="0 0 24 24" width="17" height="17" aria-hidden="true">
                    <path d="M12 19V5M6 11l6-6 6 6" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" />
                  </svg>
                )}
              </button>
            </div>
          </div>
          {ctx !== null && (
            <div className="ra-ctxbar">
              第 {ctx.round} 轮<span>·</span>阶段 {ctx.stage}<span>·</span>工具 {ctx.tool_calls} 次<span>·</span>
              上下文 ≈{fmtCtxTokens(ctx.tokens_est)} / {fmtCtxTokens(ctxBudget)} tk
              {ctx.model_context_window > 0 && (
                <>
                  <span>·</span>模型 {fmtCtxTokens(ctx.model_context_window)}
                </>
              )}
              <div className="ra-ctx-meter">
                <i style={{ width: `${ctxPct}%` }} />
              </div>
              {ctx.compressed > 0 && (
                <>
                  <span>·</span>已压缩 {ctx.compressed} 条
                </>
              )}
            </div>
          )}
        </div>
        {/* 展开条：贴在对话区右缘（main 是定位锚点），窄窗下右栏宽度可变也不跑位 */}
        {!toolOpen && (
          <button
            type="button"
            className="ra-tools-expand"
            title="展开工具区（编辑器 / 文档 / 浏览器）"
            onClick={() => {
              setToolOpen(true);
            }}
          >
            ‹ 工具
          </button>
        )}
      </main>

      {/* ===== 中间工具区：编辑器 / 文档 / 浏览器（可折叠；折叠时保持挂载只隐藏） ===== */}
      {/* 列宽由 grid 的 fr 轨道控制（等比布局），这里绝不能再钉 width，
          否则轨道收窄时整块面板会溢出轨道盖住右栏 */}
      <section className="ra-tools" style={{ display: toolOpen ? "flex" : "none" }}>
        <div className="ra-tools-drag" onMouseDown={startDrag} />
        <div className="ra-tools-head">
          <button
            type="button"
            className={`ra-tools-tab ${toolTab === "editor" ? "on" : ""}`}
            onClick={() => setToolTab("editor")}
          >
            编辑器{editTabs.length > 0 && <i>{editTabs.length}</i>}
          </button>
          <button
            type="button"
            className={`ra-tools-tab ${toolTab === "docs" ? "on" : ""}`}
            onClick={() => setToolTab("docs")}
          >
            文档
          </button>
          <button
            type="button"
            className={`ra-tools-tab ${toolTab === "browser" ? "on" : ""}`}
            onClick={() => setToolTab("browser")}
          >
            浏览器
          </button>
          <span className="ra-tools-gap" />
          <button
            type="button"
            className="ra-tools-fold"
            title="收起工具区"
            onClick={() => setToolOpen(false)}
          >
            »
          </button>
        </div>
        <div className="ra-tools-pane" style={{ display: toolTab === "editor" ? "flex" : "none" }}>
          <ResearchEditor
            sessionId={activeId ?? ""}
            tabs={editTabs}
            activeRel={activeRel}
            onSelect={setActiveRel}
            onClose={closeEditTab}
            onSaved={() => setFsRefresh((n) => n + 1)}
          />
        </div>
        <div className="ra-tools-pane" style={{ display: toolTab === "docs" ? "flex" : "none" }}>
          <ResearchDocs
            sessionId={activeId ?? ""}
            rel={docsRel}
            onOpenSource={(rel) => {
              openWorkspaceFile(rel, rel.split("/").pop() ?? rel);
              setToolTab("editor");
            }}
            onOpenLink={openInWorkbenchBrowser}
          />
        </div>
        <div className="ra-tools-pane" style={{ display: toolTab === "browser" ? "flex" : "none" }}>
          <ResearchBrowser active={toolOpen && toolTab === "browser"} />
        </div>
      </section>

      {/* ===== 右栏：综合科研面板 / 文件树，顶栏切换 ===== */}
      <aside className="ra-panel">
        <div className="ra-p-head ra-p-head-switch">
          <button
            type="button"
            className={`ra-p-view ${panelView === "panel" ? "on" : ""}`}
            onClick={() => setPanelView("panel")}
          >
            科研面板
          </button>
          <button
            type="button"
            className={`ra-p-view ${panelView === "files" ? "on" : ""}`}
            onClick={() => setPanelView("files")}
          >
            文件
          </button>
          {panelView === "panel" && (
            <button
              type="button"
              className="ra-p-link"
              onClick={() => navigate("research", { researchTarget: "insight" })}
            >
              详细面板 ↗
            </button>
          )}
        </div>
        {panelView === "files" ? (
          activeId ? (
            <ResearchFiles sessionId={activeId} onOpenFile={openWorkspaceFile} refreshKey={fsRefresh} />
          ) : (
            <div className="ra-p-empty">会话开始后，这里显示会话工作区的文件树（笔记 / 脚本 / 图表）。</div>
          )
        ) : (
          <ResearchPanelBrief session={sessionView} onNavigate={navigate} />
        )}
        <div className="ra-p-foot">切换会话后，面板随之切换到该会话自己的数据。</div>
      </aside>
      </div>

      {view === "context" && <ContextInsightsHost session={sessionView} />}
      {view === "research" && (
        <ResearchPanel
          session={sessionView}
          target={researchTarget}
          focusDocId={focusDocId}
          focusChunkId={focusChunkId}
          onNavigate={navigate}
        />
      )}
      {view === "graph" && (
        <KnowledgeGraphPage
          sessionId={activeId}
          running={running}
          focusNodeId={graphFocusId}
          onBackToChat={() => navigate("chat")}
          onOpenKnowledge={(docId, chunkId) =>
            navigate("research", {
              researchTarget: "knowledge",
              docId: docId ?? null,
              chunkId: chunkId ?? null,
            })
          }
        />
      )}
      </div>
    </div>
  );
}

function fmtCtxTokens(value: number): string {
  if (value >= 1_000_000) {
    const m = value / 1_000_000;
    return `${Number.isInteger(m) ? m : m.toFixed(2)}M`;
  }
  if (value >= 1000) {
    const k = value / 1000;
    return `${k >= 100 ? Math.round(k) : k.toFixed(1)}k`;
  }
  return String(value);
}

function formatSummary(s: ResearchSummary): string {
  const src = Object.entries(s.stats.by_source)
    .map(([k, v]) => `${k} ${v}`)
    .join(" / ");
  return [
    `覆盖 ${s.stats.total} 篇 · ${s.rounds} 轮`,
    src ? `来源：${src}` : "",
    s.stats.chinese_query_done ? "含中文检索" : "未做中文检索",
    s.stopped_reason ? `\n已停止：${s.stopped_reason}` : "",
  ]
    .filter(Boolean)
    .join("\n");
}

/** 会话回放时从落盘的 result JSON 提取一行摘要 */
function briefOf(result: unknown): string {
  try {
    const r = result as Record<string, unknown>;
    if (r === null || typeof r !== "object") return "";
    if (typeof r.error === "string") return `失败：${r.error}`;
    if (r.needs_model === true) return "返回提示词等待模型产出";
    if ("counts" in r && typeof r.counts === "object" && r.counts !== null) {
      const c = r.counts as Record<string, number>;
      return `筛选 候选${c.candidates ?? 0} 纳入${c.include ?? 0} 排除${c.exclude ?? 0}`;
    }
    if (typeof r.count === "number") return `拿到 ${r.count} 条`;
    return "完成";
  } catch {
    return "";
  }
}

function isOk(result: unknown): boolean {
  try {
    const r = result as { ok?: boolean; needs_model?: boolean } | null;
    return r?.ok === true || r?.needs_model === true;
  } catch {
    return false;
  }
}
