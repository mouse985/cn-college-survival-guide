import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  addAiModel,
  assignAiModel,
  checkAiBalance,
  clearTaskCache,
  getAiConfig,
  modelPresets,
  openExternalLink,
  openWebPage,
  probeModelCaps,
  recheckAiModel,
  removeAiModel,
  researchGetConfig,
  researchOpenApiStatus,
  researchSaveSources,
  saveAiThinkingScopes,
  saveAiToolToggles,
  saveSharedLlm,
  saveStudentProfile,
  setAiModelKey,
  taskCacheUsage,
  toolkitCatalog,
} from "../api";
import type { TaskCacheUsage } from "../api";
import { loadPace, savePace } from "../answerPace";
import type {
  AiConfigView,
  AiModelView,
  AnswerPace,
  ModelCaps,
  ModelKind,
  PresetProvider,
  ProbeOutcome,
  Role,
  ThinkingScopes,
  ToolkitCatalogItem,
  ToolToggles,
} from "../types";
import "./agentConfig.css";

type NavView = "overview" | "models" | "solver" | "research" | "interview" | "matrix";
type AgentKey = "solver" | "research" | "interview";
type AgentTab = "model" | "tools" | "thinking" | "student" | "chat" | "embed" | "sources" | "openapi";
type ToggleState = Record<AgentKey, string[] | null>;
type ToolFilter = "all" | string;

const AGENT_KEYS: AgentKey[] = ["solver", "research", "interview"];
const ALL_ROLES: Role[] = [
  "solver-control",
  "solver-worker",
  "research",
  "research-embedding",
  "research-rerank",
  "interview-coordinator",
  "interview-answerer",
];
const PAIRS: Record<"solver" | "interview", Role[]> = {
  solver: ["solver-control", "solver-worker"],
  interview: ["interview-coordinator", "interview-answerer"],
};
const ROLE_KIND: Record<Role, ModelKind> = {
  "solver-control": "llm",
  "solver-worker": "llm",
  research: "llm",
  "research-embedding": "embedding",
  "research-rerank": "rerank",
  "interview-coordinator": "llm",
  "interview-answerer": "llm",
};
const ROLE_REQUIRED: Record<Role, (keyof ModelCaps)[]> = {
  "solver-control": ["text", "image"],
  "solver-worker": ["text", "image"],
  research: ["text", "image"],
  "research-embedding": ["text"],
  "research-rerank": ["text"],
  "interview-coordinator": ["text", "audio"],
  "interview-answerer": ["text", "image"],
};
const ROLE_LABEL: Record<Role, string> = {
  "solver-control": "答题主控",
  "solver-worker": "做题助手",
  research: "科研对话",
  "research-embedding": "科研嵌入",
  "research-rerank": "科研重排",
  "interview-coordinator": "面试主控",
  "interview-answerer": "面试者",
};
const ROLE_SHORT: Record<Role, string> = {
  "solver-control": "主控",
  "solver-worker": "做题助手",
  research: "科研对话",
  "research-embedding": "嵌入",
  "research-rerank": "重排",
  "interview-coordinator": "主控",
  "interview-answerer": "面试者",
};
const ROLE_META: Record<
  Role,
  { num: string; title: string; chip: string; desc: string; req: React.ReactNode; agent: AgentKey }
> = {
  "solver-control": {
    num: "01",
    title: "主控智能体",
    chip: "调度层 · 不写答案",
    desc: "取题、审题、备附件、分批、驱动做题、回填与提交；手上握着页面操作能力，只调度不出正文。",
    req: (
      <>
        <span className="cap on">文字 ✓</span>
        <span className="cap on">图片 ✓</span>
        <span className="cap">语音 不需要</span>
      </>
    ),
    agent: "solver",
  },
  "solver-worker": {
    num: "02",
    title: "做题助手",
    chip: "作答层 · 闭卷答题",
    desc: "拿到完整题面文字作答：客观题一次补全，主观题多轮工具循环；不碰网页、不管提交，只交答案。",
    req: (
      <>
        <span className="cap on">文字 ✓</span>
        <span className="cap on">图片 ✓</span>
        <span className="cap">语音 不需要</span>
      </>
    ),
    agent: "solver",
  },
  research: {
    num: "01",
    title: "对话模型",
    chip: "运行必需 · 文字+图片",
    desc: "承担文献检索、计划、筛选判定与写作综合；从模型库引用，要求「文字 + 图片」双模态。",
    req: (
      <>
        <span className="cap on">文字 ✓</span>
        <span className="cap on">图片 ✓</span>
        <span className="cap">语音 不需要</span>
      </>
    ),
    agent: "research",
  },
  "research-embedding": {
    num: "01",
    title: "词嵌入模型",
    chip: "语义检索 · 向量化",
    desc: "把文献与问题转成向量，用于本地 RAG 召回；从模型库的「嵌入」类条目中引用。",
    req: (
      <>
        <span className="cap on">文本输入 ✓</span>
        <span className="cap">对话 / 图片 / 语音 不需要</span>
      </>
    ),
    agent: "research",
  },
  "research-rerank": {
    num: "02",
    title: "重排模型",
    chip: "精排 Top-K",
    desc: "对召回候选按相关性重新排序；从模型库的「重排」类条目中引用。",
    req: (
      <>
        <span className="cap on">Query + 文档输入 ✓</span>
        <span className="cap">对话 / 图片 / 语音 不需要</span>
      </>
    ),
    agent: "research",
  },
  "interview-coordinator": {
    num: "01",
    title: "面试主控",
    chip: "只判意图",
    desc: "听考官语音段 → 判定「说完了吗 / 是不是题」，输出严格 JSON 摘要下发给面试者；自己不出答案。",
    req: (
      <>
        <span className="cap on">文字 ✓</span>
        <span className="cap on">语音 ✓</span>
        <span className="cap">图片 不需要</span>
      </>
    ),
    agent: "interview",
  },
  "interview-answerer": {
    num: "02",
    title: "面试者",
    chip: "流式作答",
    desc: "拿主控下发的题目、主上下文与屏幕帧作答；正文流式推到悬浮窗，首字延迟保持不变。",
    req: (
      <>
        <span className="cap on">文字 ✓</span>
        <span className="cap on">图片 ✓</span>
        <span className="cap">语音 不需要</span>
      </>
    ),
    agent: "interview",
  },
};

const AGENT_META: Record<AgentKey, { badge: string; name: string; tag: string; short: string }> = {
  solver: {
    badge: "答",
    name: "答题助手",
    tag: "主控调度 + 做题助手作答 · 两角色可共用 LLM",
    short: "答题",
  },
  research: {
    badge: "研",
    name: "科研助手",
    tag: "文献检索 · 引文 · 写作 —— 对话、嵌入、重排均从模型库引用",
    short: "科研",
  },
  interview: {
    badge: "面",
    name: "面试助手",
    tag: "主控听音判题 + 面试者口述回答 · 两角色可共用 LLM",
    short: "面试",
  },
};

const CAP_KEYS: (keyof ModelCaps)[] = ["text", "image", "audio", "video"];
const CAP_LABEL: Record<string, string> = { text: "文字", image: "图片", audio: "语音", video: "视频" };
const GROUP_ORDER = ["command", "file", "plan", "convert", "web"];
const GROUP_LABEL: Record<string, string> = {
  command: "命令执行",
  file: "文件读写",
  plan: "任务计划",
  convert: "转换产物",
  web: "网页操作",
};
const TOOL_BADGE: Record<string, string> = {
  shell: "桌面",
  code_shot: "桌面",
  update_plan: "任务清单",
  web_click: "需页面",
  web_type: "需页面",
  web_wait: "需页面",
};
const THINKING_SCOPES: { key: keyof ThinkingScopes; name: string; sub: string }[] = [
  { key: "batch", name: "客观题批量", sub: "主控快车道" },
  { key: "objective", name: "客观题单题", sub: "带题干图片 / 附件" },
  { key: "subjective", name: "主观题作答", sub: "多轮工具循环" },
  { key: "classify", name: "审题", sub: "输出预算已调高" },
  { key: "recheck", name: "客观题复核", sub: "带初答候选再查一轮" },
  { key: "review", name: "主观题自检", sub: "交卷前复核完整性" },
];
const THINK_OPTIONS: { v: string; l: string }[] = [
  { v: "off", l: "关闭" },
  { v: "low", l: "低" },
  { v: "medium", l: "中" },
  { v: "high", l: "高" },
];
const SOURCES = [
  { id: "arxiv", name: "arXiv", desc: "预印本，物理 / 计算机 / 数学等，开放全文直链" },
  { id: "crossref", name: "Crossref", desc: "DOI 注册机构，覆盖面最广的题录元数据" },
  { id: "pubmed", name: "PubMed", desc: "生物医学与生命科学，含摘要" },
  { id: "openalex", name: "OpenAlex", desc: "开放学术图谱，1 亿+ 题录与引用关系" },
  { id: "doaj", name: "DOAJ", desc: "开放获取期刊目录，全部可取全文" },
  { id: "pubscholar", name: "PubScholar", desc: "中科院公益学术平台，中文文献聚合强" },
];
const TABS: Record<AgentKey, { key: AgentTab; no: string; title: string; sub: string }[]> = {
  solver: [
    { key: "model", no: "01", title: "模型接入", sub: "运行必需 · 能力门槛" },
    { key: "tools", no: "02", title: "工具能力", sub: "能做什么 · 公共工具箱" },
    { key: "thinking", no: "03", title: "深度思考", sub: "质量与成本" },
    { key: "student", no: "04", title: "学生与节奏", sub: "选填 · 署名 / 节奏 / 清理" },
  ],
  research: [
    { key: "chat", no: "01", title: "对话模型", sub: "运行必需 · 文字+图片" },
    { key: "tools", no: "02", title: "工具能力", sub: "检索与工作区工具箱" },
    { key: "embed", no: "03", title: "嵌入与重排", sub: "检索增强 · 引用模型库" },
    { key: "sources", no: "04", title: "学术平台", sub: "启用哪些文献来源" },
    { key: "openapi", no: "05", title: "开放接口", sub: "本机 HTTP · 可选" },
  ],
  interview: [
    { key: "model", no: "01", title: "模型接入", sub: "运行必需 · 主控 / 面试者" },
    { key: "tools", no: "02", title: "工具能力", sub: "选填 · 默认全关" },
  ],
};

const DEFAULT_TABS: Record<AgentKey, AgentTab> = { solver: "model", research: "chat", interview: "model" };
const EMPTY_TOGGLES: ToggleState = { solver: null, research: null, interview: null };

interface AddState {
  open: boolean;
  step: "provider" | "form";
  providerId: string | null;
  key: string;
  showKey: boolean;
  choice: string;
  customId: string;
  kind: ModelKind;
  displayName: string;
  menuOpen: boolean;
  probe: ProbeOutcome | null;
  probing: boolean;
  submitting: boolean;
}

interface QuickState {
  modelId: string;
  key: string;
  show: boolean;
  probe: ProbeOutcome | null;
  probing: boolean;
  submitting: boolean;
}

function closedAdd(): AddState {
  return {
    open: false,
    step: "provider",
    providerId: null,
    key: "",
    showKey: false,
    choice: "",
    customId: "",
    kind: "llm",
    displayName: "",
    menuOpen: false,
    probe: null,
    probing: false,
    submitting: false,
  };
}

function normalizeToggles(t: ToolToggles | undefined): ToggleState {
  return {
    solver: t?.solver === undefined ? null : t.solver,
    research: t?.research === undefined ? null : t.research,
    interview: t?.interview === undefined ? null : t.interview,
  };
}

function cleanErr(e: unknown): string {
  const raw = typeof e === "string" ? e : e instanceof Error ? e.message : String(e);
  return raw.replace(
    /^(接口返回异常|账号库读写失败|网络请求失败|网络中断\([^)]*\)|IO 错误|本地终端失败|页面适配失败):\s*/,
    "",
  );
}

function rolePair(role: Role): "solver" | "interview" | null {
  if (role === "solver-control" || role === "solver-worker") return "solver";
  if (role === "interview-coordinator" || role === "interview-answerer") return "interview";
  return null;
}

function kindLabel(kind: ModelKind): string {
  return kind === "embedding" ? "嵌入" : kind === "rerank" ? "重排" : "对话";
}

function missingCaps(role: Role, caps: ModelCaps): string[] {
  return ROLE_REQUIRED[role].filter((c) => !caps[c]);
}

function formatBytes(bytes: number): string {
  if (bytes <= 0) return "0MB";
  if (bytes < 1024) return `${bytes}B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)}KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)}MB`;
}

function tabForRole(agent: AgentKey, role: Role | null): AgentTab {
  if (agent === "research" && role && (role === "research-embedding" || role === "research-rerank")) {
    return "embed";
  }
  return DEFAULT_TABS[agent];
}

function modelCaps(node: ModelCaps, role: Role | null): React.ReactNode {
  const kind = role ? ROLE_KIND[role] : "llm";
  if (role && kind !== "llm") {
    return <span className={`cap ${node.text ? "on" : ""} need`}>{kind === "embedding" ? "向量化" : "重排"}</span>;
  }
  const need = role ? ROLE_REQUIRED[role] : [];
  return CAP_KEYS.map((key) => (
    <span
      key={key}
      className={`cap ${node[key] ? "on" : ""} ${need.includes(key) ? "need" : ""}`}
    >
      {CAP_LABEL[key]}
      {node[key] ? "" : " 缺"}
    </span>
  ));
}

export default function AgentConfig({
  onBack,
  initial = "overview",
}: {
  onBack: () => void;
  initial?: NavView;
}) {
  const [view, setView] = useState<NavView>(initial);
  const [agentTab, setAgentTab] = useState<Record<AgentKey, AgentTab>>({ ...DEFAULT_TABS });
  const [ai, setAi] = useState<AiConfigView | null>(null);
  const [presets, setPresets] = useState<PresetProvider[]>([]);
  const [catalog, setCatalog] = useState<ToolkitCatalogItem[]>([]);
  const [loadError, setLoadError] = useState("");

  const [toggles, setToggles] = useState<ToggleState>(EMPTY_TOGGLES);
  const [savedToggles, setSavedToggles] = useState<ToggleState>(EMPTY_TOGGLES);
  const togglesInited = useRef(false);
  const [toolFilter, setToolFilter] = useState<Record<AgentKey, ToolFilter>>({
    solver: "all",
    research: "all",
    interview: "all",
  });
  const [toolSearch, setToolSearch] = useState<Record<AgentKey, string>>({
    solver: "",
    research: "",
    interview: "",
  });
  const [matrixFilter, setMatrixFilter] = useState<ToolFilter>("all");
  const [matrixSearch, setMatrixSearch] = useState("");
  const [showPayload, setShowPayload] = useState(false);
  const [savingTools, setSavingTools] = useState(false);

  const [modelFilter, setModelFilter] = useState<"all" | ModelKind>("all");
  const [libraryReturn, setLibraryReturn] = useState<{ agent: AgentKey; role: Role | null } | null>(null);
  const [pickRole, setPickRole] = useState<Role | null>(null);
  const [pickBusy, setPickBusy] = useState(false);
  const [quick, setQuick] = useState<QuickState | null>(null);
  const [add, setAdd] = useState<AddState>(closedAdd);
  const [recheckingId, setRecheckingId] = useState<string | null>(null);

  const [scopesBusy, setScopesBusy] = useState(false);
  const [student, setStudent] = useState({ name: "", student_id: "", class_name: "" });
  const [studentBusy, setStudentBusy] = useState(false);
  const [pace, setPaceState] = useState<AnswerPace>("human");
  const [cacheUsage, setCacheUsage] = useState<TaskCacheUsage | null>(null);
  const [cacheBusy, setCacheBusy] = useState(false);
  const [balance, setBalance] = useState("—");
  const [balanceAt, setBalanceAt] = useState("");
  const [balanceBusy, setBalanceBusy] = useState(false);

  const [sources, setSources] = useState<string[]>([]);
  const [sourcesBusy, setSourcesBusy] = useState(false);
  const [openApi, setOpenApi] = useState<{ running: boolean; port: number | null; token: string } | null>(null);
  const [tokenShown, setTokenShown] = useState(false);

  const [toast, setToast] = useState("");
  const toastTimer = useRef<number | undefined>(undefined);
  const showToast = useCallback((msg: string) => {
    setToast(msg);
    window.clearTimeout(toastTimer.current);
    toastTimer.current = window.setTimeout(() => setToast(""), 2600);
  }, []);

  const applyAi = useCallback((next: AiConfigView) => {
    setAi(next);
    if (!togglesInited.current) {
      const normalized = normalizeToggles(next.tool_toggles);
      setToggles(normalized);
      setSavedToggles(normalized);
      togglesInited.current = true;
    }
    setStudent(next.student);
  }, []);

  useEffect(() => {
    let alive = true;
    (async () => {
      try {
        const [cfg, ps, cat, rc, oa] = await Promise.all([
          getAiConfig(),
          modelPresets(),
          toolkitCatalog(),
          researchGetConfig(),
          researchOpenApiStatus(),
        ]);
        if (!alive) return;
        setPresets(ps);
        setCatalog(cat);
        applyAi(cfg);
        setSources(rc.sources);
        setOpenApi(oa);
        setPaceState(loadPace());
        try {
          const usage = await taskCacheUsage();
          if (alive) setCacheUsage(usage);
        } catch {
          /* 题目工程占用读取失败不阻塞配置页 */
        }
      } catch (e) {
        if (alive) setLoadError(cleanErr(e));
      }
    })();
    return () => {
      alive = false;
    };
  }, [applyAi]);

  useEffect(() => {
    if (initial !== "overview") setView(initial);
  }, [initial]);

  const solverReady = ai?.role_status["solver-worker"]?.ready ?? false;
  const refreshBalance = useCallback(
    async (silent: boolean) => {
      if (!solverReady) {
        setBalance("未接入 LLM");
        setBalanceAt("");
        return;
      }
      if (!silent) setBalanceBusy(true);
      try {
        const text = await checkAiBalance();
        const matched = text.match(/余额可用：\s*([0-9.]+)\s*(\w+)/);
        setBalance(matched ? (matched[2] === "CNY" ? `¥ ${matched[1]}` : `${matched[1]} ${matched[2]}`) : text);
        setBalanceAt(`${new Date().toTimeString().slice(0, 8)} 更新`);
      } catch (e) {
        setBalance(cleanErr(e));
        setBalanceAt(`${new Date().toTimeString().slice(0, 8)} 更新`);
        if (!silent) showToast(cleanErr(e));
      } finally {
        if (!silent) setBalanceBusy(false);
      }
    },
    [solverReady, showToast],
  );

  useEffect(() => {
    void refreshBalance(true);
    if (!solverReady) return;
    const timer = window.setInterval(() => void refreshBalance(true), 30000);
    return () => window.clearInterval(timer);
  }, [refreshBalance, solverReady]);

  const modelById = useCallback(
    (id: string | null | undefined): AiModelView | undefined =>
      id ? ai?.models.find((m) => m.id === id) : undefined,
    [ai],
  );

  const enabledList = useCallback(
    (state: ToggleState, agent: AgentKey) => {
      const picked = state[agent];
      if (picked === null) return catalog.filter((t) => t.default_on[agent]).map((t) => t.name);
      const merged = [...picked];
      for (const t of catalog) {
        if (t.default_on[agent] && !merged.includes(t.name)) merged.push(t.name);
      }
      return merged;
    },
    [catalog],
  );

  const isToolOn = useCallback(
    (state: ToggleState, agent: AgentKey, name: string) => enabledList(state, agent).includes(name),
    [enabledList],
  );

  const toggleTool = useCallback(
    (agent: AgentKey, name: string) => {
      setToggles((prev) => {
        const list = enabledList(prev, agent);
        const next = list.includes(name) ? list.filter((n) => n !== name) : [...list, name];
        return { ...prev, [agent]: next };
      });
    },
    [enabledList],
  );

  const setGroup = useCallback(
    (agent: AgentKey, group: string, on: boolean) => {
      setToggles((prev) => {
        const list = enabledList(prev, agent);
        const names = catalog.filter((t) => t.group === group).map((t) => t.name);
        const next = on
          ? Array.from(new Set([...list, ...names]))
          : list.filter((n) => !names.includes(n));
        return { ...prev, [agent]: next };
      });
    },
    [catalog, enabledList],
  );

  const setAllGroup = useCallback(
    (agent: AgentKey, group: string, on: boolean) => setGroup(agent, group, on),
    [setGroup],
  );

  const dirtyPairs = useMemo(() => {
    if (!catalog.length) return 0;
    let n = 0;
    for (const agent of AGENT_KEYS) {
      for (const t of catalog) {
        if (isToolOn(toggles, agent, t.name) !== isToolOn(savedToggles, agent, t.name)) n += 1;
      }
    }
    return n;
  }, [catalog, isToolOn, savedToggles, toggles]);

  const saveToggles = async () => {
    setSavingTools(true);
    try {
      const payload: ToolToggles = {
        solver: toggles.solver,
        research: toggles.research,
        interview: toggles.interview,
      };
      const next = await saveAiToolToggles(payload);
      applyAi(next);
      const saved = normalizeToggles(next.tool_toggles);
      setToggles(saved);
      setSavedToggles(saved);
      showToast(`已保存工具开关：${dirtyPairs} 项改动已生效`);
    } catch (e) {
      showToast(cleanErr(e));
    } finally {
      setSavingTools(false);
    }
  };

  const revertToggles = () => {
    setToggles(savedToggles);
    showToast("已还原到上次保存的工具开关");
  };

  const agentReady = useCallback(
    (agent: AgentKey): boolean => {
      if (!ai) return false;
      const roles: Role[] =
        agent === "solver"
          ? ["solver-control", "solver-worker"]
          : agent === "research"
            ? ["research", "research-embedding", "research-rerank"]
            : ["interview-coordinator", "interview-answerer"];
      return roles.every((r) => ai.role_status[r]?.ready);
    },
    [ai],
  );

  const openLibraryFor = (role: Role) => {
    const agent = ROLE_META[role].agent;
    setPickRole(null);
    setLibraryReturn({ agent, role });
    setView("models");
  };

  const goModelLibraryFromPick = () => {
    if (!pickRole) return;
    openLibraryFor(pickRole);
  };

  const assignRoleModel = async (role: Role, model: AiModelView) => {
    setPickBusy(true);
    try {
      const next = await assignAiModel(role, model.id);
      applyAi(next);
      setPickRole(null);
      showToast(`已为「${ROLE_LABEL[role]}」接入「${model.display_name}」`);
    } catch (e) {
      showToast(cleanErr(e));
    } finally {
      setPickBusy(false);
    }
  };

  const toggleShared = async (pair: "solver" | "interview") => {
    if (!ai) return;
    const on = ai.shared_llm[pair].enabled;
    try {
      const next = await saveSharedLlm(pair, !on, null);
      applyAi(next);
      showToast(!on ? "已开启共用 LLM，两个角色使用同一模型" : "已关闭共用 LLM，两个角色各自独立配置");
    } catch (e) {
      showToast(cleanErr(e));
    }
  };

  const changeSharedSource = async (pair: "solver" | "interview", source: Role) => {
    try {
      const next = await saveSharedLlm(pair, true, source);
      applyAi(next);
      showToast(`已切换共用来源：${ROLE_LABEL[source]}`);
    } catch (e) {
      showToast(cleanErr(e));
    }
  };

  const openQuickKey = (m: AiModelView) => {
    setQuick({ modelId: m.id, key: "", show: false, probe: null, probing: false, submitting: false });
  };

  const runQuickProbe = async () => {
    if (!quick || !ai) return;
    const m = modelById(quick.modelId);
    if (!m) return;
    const key = quick.key.trim();
    if (!key) {
      showToast("请先填入 API Key");
      return;
    }
    setQuick((q) => (q ? { ...q, probing: true, probe: null } : q));
    try {
      const outcome = await probeModelCaps(m.kind, m.provider, m.model_id, key);
      setQuick((q) => (q ? { ...q, probing: false, probe: outcome } : q));
    } catch (e) {
      setQuick((q) => (q ? { ...q, probing: false, probe: null } : q));
      showToast(cleanErr(e));
    }
  };

  const submitQuickKey = async () => {
    if (!quick || !quick.probe?.ok) return;
    const m = modelById(quick.modelId);
    if (!m) return;
    setQuick((q) => (q ? { ...q, submitting: true } : q));
    try {
      const next = await setAiModelKey(m.id, quick.key.trim(), quick.probe.probe_id);
      applyAi(next);
      setQuick(null);
      showToast(`已填入「${m.display_name}」的 API Key，自检通过并启用`);
    } catch (e) {
      setQuick((q) => (q ? { ...q, submitting: false } : q));
      showToast(cleanErr(e));
    }
  };

  const doRecheck = async (m: AiModelView) => {
    const before = ai;
    setRecheckingId(m.id);
    try {
      const res = await recheckAiModel(m.id);
      applyAi(res.view);
      let msg = "";
      if (!res.result.ok) {
        msg = `「${m.display_name}」自检未通过：${res.result.summary}`;
      } else if (m.kind === "embedding") {
        msg = "嵌入自检通过：向量化可用";
      } else if (m.kind === "rerank") {
        msg = "重排自检通过：query + 文档相关性返回正常";
      } else {
        msg = "能力自检通过：文字 / 图片 / 语音按模型能力记录";
      }
      if (before) {
        const dropped = ALL_ROLES.filter(
          (r) => before.role_status[r]?.ready && !res.view.role_status[r]?.ready,
        );
        if (dropped.length) {
          msg += `；${dropped.map((r) => ROLE_LABEL[r]).join("、")} 因能力变化不再可用`;
        }
      }
      showToast(msg);
    } catch (e) {
      showToast(cleanErr(e));
    } finally {
      setRecheckingId(null);
    }
  };

  const doRemove = async (m: AiModelView) => {
    const used = ALL_ROLES.filter((r) => ai?.role_status[r]?.effective === m.id);
    try {
      const next = await removeAiModel(m.id);
      applyAi(next);
      showToast(
        used.length
          ? `已移除模型，「${used.map((r) => ROLE_LABEL[r]).join("、")}」需重新配置`
          : "模型已从模型库移除",
      );
    } catch (e) {
      showToast(cleanErr(e));
    }
  };

  const openAddModal = (returnRole: Role | null) => {
    setAdd({ ...closedAdd(), open: true, step: "provider" });
    if (returnRole) {
      setLibraryReturn((prev) => {
        if (prev && prev.role === returnRole) return prev;
        return { agent: ROLE_META[returnRole].agent, role: returnRole };
      });
    }
  };

  const closeAddModal = () => setAdd(closedAdd());

  const chooseProvider = (p: PresetProvider) => {
    const first = p.models[0];
    setAdd((s) => ({
      ...s,
      step: "form",
      providerId: p.id,
      key: "",
      showKey: false,
      choice: first ? first.id : "__custom__",
      customId: "",
      kind: first ? first.kind : "llm",
      displayName: "",
      menuOpen: false,
      probe: null,
      probing: false,
      submitting: false,
    }));
  };

  const currentAddPreset = presets.find((p) => p.id === add.providerId);
  const currentAddModel = currentAddPreset?.models.find((m) => m.id === add.choice);
  const addKind: ModelKind = add.choice === "__custom__" ? add.kind : (currentAddModel?.kind ?? add.kind);
  const addModelId = add.choice === "__custom__" ? add.customId.trim() : add.choice;
  const addVideoDeclared = addKind === "llm" && !!currentAddModel?.video;

  const runAddProbe = async () => {
    if (!add.providerId) return;
    const key = add.key.trim();
    if (!addModelId) {
      showToast("请填写或选择模型 ID");
      return;
    }
    if (!key) {
      showToast("请先填入 API Key");
      return;
    }
    setAdd((s) => ({ ...s, probing: true, probe: null, menuOpen: false }));
    try {
      const outcome = await probeModelCaps(addKind, add.providerId, addModelId, key);
      setAdd((s) => ({ ...s, probing: false, probe: outcome }));
    } catch (e) {
      setAdd((s) => ({ ...s, probing: false, probe: null }));
      showToast(cleanErr(e));
    }
  };

  const submitAdd = async () => {
    if (!add.providerId || !add.probe?.ok || add.submitting) return;
    setAdd((s) => ({ ...s, submitting: true }));
    const ret = libraryReturn;
    try {
      const res = await addAiModel(
        addKind,
        add.providerId,
        addModelId,
        add.displayName.trim(),
        add.key.trim(),
        add.probe.probe_id,
      );
      let next = res.view;
      const added = next.models.find((m) => m.id === res.id);
      let assignedRole: Role | null = null;
      let assignErr = "";
      if (ret?.role && added) {
        let target = ret.role;
        const pair = rolePair(ret.role);
        if (pair) {
          const sh = next.shared_llm[pair];
          if (sh.enabled && sh.source !== ret.role) target = sh.source;
        }
        if (ROLE_KIND[target] !== added.kind) {
          assignErr = `「${ROLE_LABEL[target]}」需要${kindLabel(ROLE_KIND[target])}模型，该模型类型不匹配，未自动引用`;
        } else {
          const miss = missingCaps(target, added.caps);
          if (miss.length) {
            assignErr = `「${added.display_name}」缺少${miss.map((c) => CAP_LABEL[c]).join("、")}能力，未自动引用给「${ROLE_LABEL[target]}」`;
          } else {
            try {
              next = await assignAiModel(target, res.id);
              assignedRole = target;
            } catch (e) {
              assignErr = `模型已添加，但自动引用失败：${cleanErr(e)}`;
            }
          }
        }
      }
      applyAi(next);
      setAdd(closedAdd());
      if (ret) {
        setLibraryReturn(null);
        setView(ret.agent);
        setAgentTab((prev) => ({ ...prev, [ret.agent]: tabForRole(ret.agent, ret.role) }));
        if (assignErr) showToast(assignErr);
        else if (assignedRole)
          showToast(
            `已添加「${added?.display_name ?? "模型"}」并引用给「${ROLE_LABEL[assignedRole]}」`,
          );
        else showToast(`已添加「${added?.display_name ?? "模型"}」到模型库`);
      } else {
        showToast(`已添加「${added?.display_name ?? "模型"}」到模型库`);
      }
    } catch (e) {
      setAdd((s) => ({ ...s, submitting: false }));
      showToast(cleanErr(e));
    }
  };

  const saveScopes = async (key: keyof ThinkingScopes, value: string) => {
    if (!ai || scopesBusy) return;
    const next: ThinkingScopes = { ...ai.thinking_scopes, [key]: value as ThinkingScopes[typeof key] };
    setScopesBusy(true);
    try {
      const view2 = await saveAiThinkingScopes(next);
      applyAi(view2);
      showToast("已生效，下一题开始使用该档位");
    } catch (e) {
      showToast(cleanErr(e));
    } finally {
      setScopesBusy(false);
    }
  };

  const saveStudent = async () => {
    setStudentBusy(true);
    try {
      const next = await saveStudentProfile(student.name, student.student_id, student.class_name);
      applyAi(next);
      showToast("学生信息已保存");
    } catch (e) {
      showToast(cleanErr(e));
    } finally {
      setStudentBusy(false);
    }
  };

  const changePace = (p: AnswerPace) => {
    savePace(p);
    setPaceState(p);
    showToast(p === "fast" ? "已切换为快速节奏" : "已切换为拟人节奏");
  };

  const clearCache = async () => {
    setCacheBusy(true);
    try {
      const report = await clearTaskCache();
      showToast(report || "题目工程已清空");
      const usage = await taskCacheUsage();
      setCacheUsage(usage);
    } catch (e) {
      showToast(cleanErr(e));
    } finally {
      setCacheBusy(false);
    }
  };

  const toggleSource = async (id: string) => {
    if (sourcesBusy) return;
    const on = sources.includes(id);
    const next = on ? sources.filter((s) => s !== id) : [...sources, id];
    setSourcesBusy(true);
    try {
      const saved = await researchSaveSources(next);
      setSources(saved.sources);
      showToast(`${on ? "已停用" : "已启用"} ${SOURCES.find((s) => s.id === id)?.name ?? id}`);
    } catch (e) {
      showToast(cleanErr(e));
    } finally {
      setSourcesBusy(false);
    }
  };

  const openApiUrl = `http://127.0.0.1:${openApi?.port ?? 39174}`;
  const copyToken = async () => {
    if (!openApi?.token) {
      showToast("开放接口尚未启动");
      return;
    }
    try {
      await navigator.clipboard.writeText(openApi.token);
      showToast("接入令牌已复制");
    } catch {
      showToast("复制失败，请手动选择令牌复制");
    }
  };
  const openApiDocs = () => {
    if (!openApi?.running) {
      showToast("开放接口未启动，无法打开接口说明");
      return;
    }
    void openWebPage(`${openApiUrl}/help`);
  };

  const goAgent = (agent: AgentKey, tab: AgentTab = DEFAULT_TABS[agent]) => {
    setAgentTab((prev) => ({ ...prev, [agent]: tab }));
    setView(agent);
  };

  useEffect(() => {
    if (view === "solver" && agentTab.solver === "student") {
      void taskCacheUsage()
        .then(setCacheUsage)
        .catch(() => undefined);
    }
  }, [view, agentTab.solver]);

  if (loadError) {
    return (
      <div className="ac-root">
        <div className="wrap">
          <div className="view on">
            <div className="view-scroll">
              <div className="v-head">
                <div className="badge">!</div>
                <div>
                  <h2>配置读取失败</h2>
                  <div className="tag">{loadError}</div>
                </div>
              </div>
              <button className="btn" onClick={onBack}>
                返回
              </button>
            </div>
          </div>
        </div>
      </div>
    );
  }

  if (!ai) {
    return (
      <div className="ac-root">
        <div className="wrap">
          <div className="view on">
            <div className="view-scroll">
              <div className="v-head">
                <div className="badge">…</div>
                <div>
                  <h2>正在读取智能体配置</h2>
                  <div className="tag">模型库 · 角色绑定 · 工具开关</div>
                </div>
              </div>
            </div>
          </div>
        </div>
      </div>
    );
  }

  const sharedOf = (pair: "solver" | "interview") => ai.shared_llm[pair];
  const effectiveOf = (role: Role) => modelById(ai.role_status[role]?.effective);

  const renderCurrentModel = (role: Role) => {
    const st = ai.role_status[role];
    const model = st?.effective ? modelById(st.effective) : undefined;
    const pair = rolePair(role);
    if (st?.ready && model) {
      const shared = pair ? sharedOf(pair) : null;
      const isSource = !!shared?.enabled && shared.source === role;
      const isFollow = !!shared?.enabled && shared!.source !== role;
      return (
        <div className="current-model">
          <div className="cm-ico">{model.provider_name.slice(0, 2)}</div>
          <div className="cm-main">
            <div className="cm-name">
              {model.display_name}
              <span className={`mc-kind ${model.kind === "embedding" ? "embed" : model.kind === "rerank" ? "rerank" : ""}`}>
                {kindLabel(model.kind)}
              </span>
              <span className="chip">{model.provider_name}</span>
            </div>
            <div className="cm-sub">
              {model.model_id} · 密钥 {model.key_masked || "已配置"}
              {model.tested_at ? ` · 自检 ${model.tested_at}` : ""}
            </div>
            <div className="cm-foot">
              <div className="cap-badges">{modelCaps(model.caps, role)}</div>
              {pair && shared && (
                <span className={`cm-share ${isFollow ? "follow" : isSource ? "" : "solo"}`}>
                  <span className="cs-dot" />
                  {isSource
                    ? "共用 LLM · 来源"
                    : isFollow
                      ? `共用 LLM · 跟随${ROLE_SHORT[shared.source]}`
                      : "未共用 · 独立配置"}
                </span>
              )}
            </div>
          </div>
        </div>
      );
    }
    const missLabel =
      ROLE_KIND[role] === "embedding"
        ? "未配置嵌入模型"
        : ROLE_KIND[role] === "rerank"
          ? "未配置重排模型"
          : "未接入 LLM 模型";
    return (
      <button className="model-missing" title={st?.reason || undefined} onClick={() => openLibraryFor(role)}>
        <span>{missLabel}，请前往模型库添加模型 →</span>
      </button>
    );
  };

  const renderRoleCard = (role: Role) => {
    const meta = ROLE_META[role];
    const st = ai.role_status[role];
    const pair = rolePair(role);
    const shared = pair ? sharedOf(pair) : null;
    const isFollow = !!shared?.enabled && shared!.source !== role;
    return (
      <div key={role} className={`card role-card ${isFollow ? "following" : ""}`}>
        <div className="card-head">
          <span className="card-title">
            <span className="num">{meta.num}</span>
            {meta.title}
          </span>
          <span className={`chip ${st?.ready ? "ok" : "warn"} push`}>
            <span className="dot" />
            {st?.ready ? "已接入" : "未接入"}
          </span>
        </div>
        <p className="card-desc">{meta.desc}</p>
        <div className="require-line" style={{ margin: "8px 0 9px" }}>
          角色门槛：{meta.req}
        </div>
        {renderCurrentModel(role)}
        <div className="actions role-actions">
          <button className="btn" onClick={() => setPickRole(role)}>
            更换模型
          </button>
        </div>
      </div>
    );
  };

  const roleStatusLine = (role: Role) => {
    const st = ai.role_status[role];
    const model = effectiveOf(role);
    const pair = rolePair(role);
    const shared = pair ? sharedOf(pair) : null;
    const isSource = !!shared?.enabled && shared.source === role;
    const isFollow = !!shared?.enabled && shared!.source !== role;
    const offlineLabel =
      ROLE_KIND[role] === "embedding"
        ? "未配置模型"
        : ROLE_KIND[role] === "rerank"
          ? "未配置模型"
          : "未接入 LLM";
    const tag = pair
      ? isSource
        ? { cls: "", text: "共用" }
        : isFollow
          ? { cls: "follow", text: "跟随" }
          : { cls: "solo", text: "独立" }
      : null;
    return (
      <div key={role} className={`a-roleline ${st?.ready ? "" : "offline"}`}>
        <div className="rl-head">
          <span className="rl-name">{ROLE_LABEL[role]}</span>
          {tag && <span className={`rl-tag ${tag.cls}`}>{tag.text}</span>}
        </div>
        <span className="rl-model">{st?.ready && model ? model.display_name : offlineLabel}</span>
      </div>
    );
  };

  const agentOverviewCard = (agent: AgentKey) => {
    const meta = AGENT_META[agent];
    const ready = agentReady(agent);
    const roles: Role[] =
      agent === "solver"
        ? ["solver-control", "solver-worker"]
        : agent === "research"
          ? ["research", "research-embedding", "research-rerank"]
          : ["interview-coordinator", "interview-answerer"];
    const onCount = enabledList(toggles, agent).length;
    const alert =
      agent === "research"
        ? !ai.role_status.research?.ready
          ? "未配置 LLM · 无法使用"
          : !ready
            ? "未配置嵌入 / 重排模型"
            : ""
        : !ready
          ? "未配置 LLM · 无法使用"
          : "";
    const metric: { v: string | number; unit?: string; k: string }[] =
      agent === "solver"
        ? [
            { v: onCount, unit: "件", k: "可用工具" },
            { v: pace === "fast" ? "快速" : "拟人", k: "答题节奏" },
          ]
        : agent === "research"
          ? [
              { v: sources.length, unit: "个", k: "检索源" },
              { v: onCount, unit: "件", k: "可用工具" },
            ]
          : [
              { v: onCount, unit: "件", k: "可用工具" },
              { v: 2, unit: "角色", k: "主控 + 面试者" },
            ];
    return (
      <button key={agent} className={`agent-card ${ready ? "" : "offline"}`} onClick={() => goAgent(agent)}>
        <div className="a-top">
          <span className="a-badge">{meta.badge}</span>
          <div className="a-meta">
            <div className="a-name">{meta.name}</div>
            <div className="a-role">{meta.tag}</div>
          </div>
        </div>
        <div className="a-models">{roles.map(roleStatusLine)}</div>
        {alert && <div className="a-alert">{alert}</div>}
        <div className="a-metrics">
          {metric.map((m) => (
            <div className="a-metric" key={m.k}>
              <div className="v">
                {m.v}
                {m.unit && <span> {m.unit}</span>}
              </div>
              <div className="k">{m.k}</div>
            </div>
          ))}
        </div>
        <div className="a-foot">
          <span className="a-foot-note">{ready ? "运行就绪" : "待配置"}</span>
          <span className="go">
            进入配置 <span>→</span>
          </span>
        </div>
      </button>
    );
  };

  const groupsPresent = GROUP_ORDER.filter((g) => catalog.some((t) => t.group === g));
  const readyModels = ai.models.filter((m) => m.has_key && m.caps.text).length;
  const readyAgents = AGENT_KEYS.filter(agentReady).length;
  const toolOnTotal = AGENT_KEYS.reduce((sum, a) => sum + enabledList(toggles, a).length, 0);

  const renderToolPanel = (agent: AgentKey) => {
    const isInterview = agent === "interview";
    const groups = groupsPresent;
    const defaultDesc =
      agent === "solver"
        ? "做题默认全开，update_plan 默认关闭；工具面按桌面能力裁剪。"
        : agent === "research"
          ? "科研默认全部开启，含 update_plan 用于长任务步骤管理。"
          : "面试默认全部关闭，含 update_plan；打开后走轻循环（最多 2 次调用 / 20 秒总预算）。";
    const mode = toggles[agent] === null ? "default" : "custom";
    const filt = toolFilter[agent];
    const search = toolSearch[agent].trim().toLowerCase();
    const visibleGroups = groups.filter((g) => filt === "all" || filt === g);
    const enabledCount = enabledList(toggles, agent).length;
    return (
      <>
        {isInterview && (
          <div className="callout amber">
            <span className="ic">!</span>
            <div>
              面试场景是轻循环：开启工具后，作答前最多执行 <b>2 次</b>工具调用，单次 <b>8 秒</b>、总预算{" "}
              <b>20 秒</b>；超时或失败直接按已有上下文继续作答，最后一轮仍走流式输出。
            </div>
          </div>
        )}
        <div className="card">
          <div className="card-head">
            <span className="card-title">
              <span className="num">01</span>开关模式
            </span>
            <span className={`chip ${mode === "default" ? "ok" : "warn"} push`}>
              {mode === "default" ? "跟随默认" : "自定义清单"}
            </span>
          </div>
          <div className="seg">
            <button
              className={`seg-item ${mode === "default" ? "on" : ""}`}
              onClick={() => setToggles((p) => ({ ...p, [agent]: null }))}
            >
              跟随默认
            </button>
            <button
              className={`seg-item ${mode === "custom" ? "on" : ""}`}
              onClick={() =>
                setToggles((p) => (p[agent] === null ? { ...p, [agent]: enabledList(p, agent) } : p))
              }
            >
              自定义
            </button>
          </div>
          <p className="hint">
            {defaultDesc} 当前启用 <b>{enabledCount}</b> / {catalog.length} 件；拨动任一开关会自动转入自定义清单。
          </p>
        </div>
        <div className="tool-toolbar">
          <input
            className="search"
            value={toolSearch[agent]}
            placeholder="搜索工具名或说明…"
            onChange={(e) => setToolSearch((p) => ({ ...p, [agent]: e.target.value }))}
          />
          <div className="filter-chips">
            <button
              className={`fchip ${filt === "all" ? "on" : ""}`}
              onClick={() => setToolFilter((p) => ({ ...p, [agent]: "all" }))}
            >
              全部
            </button>
            {groups.map((g) => (
              <button
                key={g}
                className={`fchip ${filt === g ? "on" : ""}`}
                onClick={() => setToolFilter((p) => ({ ...p, [agent]: g }))}
              >
                {GROUP_LABEL[g] ?? g}
              </button>
            ))}
          </div>
        </div>
        {(() => {
          let rendered = 0;
          const blocks = visibleGroups.map((g) => {
            const all = catalog.filter((t) => t.group === g);
            const items = all.filter(
              (t) =>
                !search ||
                t.name.toLowerCase().includes(search) ||
                t.description.toLowerCase().includes(search),
            );
            if (!items.length) return null;
            rendered += 1;
            const onCount = all.filter((t) => isToolOn(toggles, agent, t.name)).length;
            const allOn = onCount === all.length;
            return (
              <div className="tool-group" key={g}>
                <div className="tgroup-head">
                  <span className="tgroup-name">{GROUP_LABEL[g] ?? g}</span>
                  <span className="tgroup-meta">
                    {onCount}/{all.length}
                  </span>
                  <button
                    className="btn sm ghost"
                    onClick={() => setAllGroup(agent, g, !allOn)}
                  >
                    {allOn ? "整组关闭" : "整组开启"}
                  </button>
                </div>
                {items.map((t) => {
                  const on = isToolOn(toggles, agent, t.name);
                  const def = t.default_on[agent];
                  return (
                    <div className="tool" key={t.name}>
                      <div className="t-main">
                        <div className="t-line">
                          <span className="t-name">{t.name}</span>
                          {TOOL_BADGE[t.name] && <span className="tag">{TOOL_BADGE[t.name]}</span>}
                          <span className={`tag ${def ? "def" : "off"}`}>{def ? "默认开" : "默认关"}</span>
                        </div>
                        <div className="t-desc">{t.description}</div>
                      </div>
                      <button
                        className={`switch ${on ? "on" : ""}`}
                        role="switch"
                        aria-checked={on}
                        aria-label={`${t.name} 开关`}
                        onClick={() => toggleTool(agent, t.name)}
                      />
                    </div>
                  );
                })}
              </div>
            );
          });
          if (!rendered) {
            return (
              <div className="card">
                <p className="hint">没有匹配的工具，换个关键词试试。</p>
              </div>
            );
          }
          return blocks;
        })()}
      </>
    );
  };

  const renderSharedBox = (pair: "solver" | "interview") => {
    const sh = sharedOf(pair);
    const roles = PAIRS[pair];
    return (
      <div className={`share-box ${sh.enabled ? "" : "off"}`}>
        <span className="share-title">多智能体共用 LLM</span>
        <button
          className={`switch ${sh.enabled ? "on" : ""}`}
          role="switch"
          aria-checked={sh.enabled}
          aria-label="多智能体共用 LLM"
          onClick={() => void toggleShared(pair)}
        />
        <select
          className="share-select"
          aria-label="共用哪个智能体的 LLM"
          value={sh.source}
          disabled={!sh.enabled}
          onChange={(e) => void changeSharedSource(pair, e.target.value as Role)}
        >
          <option value={roles[0]}>{pair === "solver" ? "用主控的 LLM" : "用主控的 LLM"}</option>
          <option value={roles[1]}>{pair === "solver" ? "用做题助手的 LLM" : "用面试者的 LLM"}</option>
        </select>
      </div>
    );
  };

  const renderAgentHeader = (agent: AgentKey) => {
    const meta = AGENT_META[agent];
    const ready = agentReady(agent);
    const onCount = enabledList(toggles, agent).length;
    return (
      <div className="v-head">
        <div className="badge">{meta.badge}</div>
        <div>
          <h2>{meta.name}</h2>
          <div className="tag">{meta.tag}</div>
        </div>
        <div className="right head-side">
          <div className="head-chips">
            {agent === "research" ? (
              <span className={`chip ${ai.role_status.research?.ready ? "ok" : "warn"}`}>
                <span className="dot" />
                {ai.role_status.research?.ready ? "对话已配置" : "未接入 LLM"}
              </span>
            ) : (
              <span className={`chip ${ready ? "ok" : "warn"}`}>
                <span className="dot" />
                {ready ? "已接入" : "未接入"}
              </span>
            )}
            <span className="chip">
              工具 {onCount}/{catalog.length}
            </span>
          </div>
          {(agent === "solver" || agent === "interview") && renderSharedBox(agent)}
        </div>
      </div>
    );
  };

  const renderSubtabs = (agent: AgentKey) => (
    <div className="subtabs">
      {TABS[agent].map((t) => (
        <button
          key={t.key}
          className={`subtab ${agentTab[agent] === t.key ? "on" : ""}`}
          onClick={() => setAgentTab((p) => ({ ...p, [agent]: t.key }))}
        >
          <span className="st-no">{t.no}</span>
          <span className="st-txt">
            {t.title}
            <small>{t.sub}</small>
          </span>
        </button>
      ))}
    </div>
  );

  const roleBanner = (roles: Role[]) => {
    const missingRole = roles.find((r) => !ai.role_status[r]?.ready);
    if (!missingRole) {
      const okText =
        roles.includes("research")
          ? "对话、嵌入与重排均已接入，科研检索增强可用"
          : "已接入 LLM 模型，两个角色可正常运行";
      const firstReady = effectiveOf(roles[0]);
      return (
        <div className="llm-status ok">
          <span className="ls-dot" />
          <div>
            <b>{okText}</b>
            <div className="ls-sub">
              当前引用：{firstReady?.display_name ?? "—"} · 会随着模型库变更即时生效
            </div>
          </div>
          <button className="ls-link" onClick={() => setView("models")}>
            管理模型库 →
          </button>
        </div>
      );
    }
    const label = ROLE_KIND[missingRole] === "llm" ? "未配置 LLM" : "未配置嵌入 / 重排模型";
    return (
      <button className="llm-status miss" onClick={() => openLibraryFor(missingRole)}>
        <span className="ls-dot" />
        <div>
          <b>{label} · 无法使用</b>
          <div className="ls-sub">
            {ROLE_LABEL[missingRole]}尚未接入：{ai.role_status[missingRole]?.reason || "请前往模型库添加模型"}
          </div>
        </div>
        <span className="ls-link">前往模型库 →</span>
      </button>
    );
  };

  const filteredModels = ai.models.filter((m) => modelFilter === "all" || m.kind === modelFilter);

  const modelCounts = {
    all: ai.models.length,
    llm: ai.models.filter((m) => m.kind === "llm").length,
    embedding: ai.models.filter((m) => m.kind === "embedding").length,
    rerank: ai.models.filter((m) => m.kind === "rerank").length,
  };

  const pickRoleMeta = pickRole ? ROLE_META[pickRole] : null;
  const pickModels = pickRole
    ? ai.models.filter((m) => m.kind === ROLE_KIND[pickRole])
    : [];

  const quickModel = quick ? modelById(quick.modelId) : undefined;
  const quickPreset = quickModel ? presets.find((p) => p.id === quickModel.provider) : undefined;

  const renderAddRows = () => {
    if (addKind !== "llm") {
      return (
        <div className="cap-row" data-cap="text">
          <span className="cr-name">{addKind === "embedding" ? "向量化" : "重排"}</span>
          <span className="hint" style={{ margin: 0 }}>
            {addKind === "embedding" ? "发送最小文本向量化请求（必测）" : "发送 query + 文档相关性排序（必测）"}
          </span>
          <AddRowState add={add} cap="text" />
        </div>
      );
    }
    const rows: { cap: string; name: string; hint: string; show: boolean }[] = [
      { cap: "text", name: "文字", hint: "发送 1 个 token 文本（必测）", show: true },
      { cap: "image", name: "图片", hint: "发送 256×256 PNG 图片（视觉能力）", show: true },
      { cap: "audio", name: "语音", hint: "发送 1 秒 WAV 音频（面试主控需要）", show: true },
      { cap: "video", name: "视频", hint: "发送 2 秒 MP4 视频（四模态模型）", show: addVideoDeclared },
    ];
    return rows
      .filter((r) => r.show)
      .map((r) => (
        <div className="cap-row" data-cap={r.cap} key={r.cap}>
          <span className="cr-name">{r.name}</span>
          <span className="hint" style={{ margin: 0 }}>
            {r.hint}
          </span>
          <AddRowState add={add} cap={r.cap} />
        </div>
      ));
  };

  const addResultNode = (() => {
    if (add.probing) return <div className="add-result">正在发起真实最小请求，请稍候…</div>;
    if (!add.probe) return null;
    return (
      <div className={`add-result ${add.probe.ok ? "ok" : "err"}`}>
        {add.probe.ok
          ? `自检通过（${add.probe.duration_ms}ms）：${add.probe.summary}`
          : `自检未通过：${add.probe.summary}`}
      </div>
    );
  })();

  return (
    <div className="ac-root">
      <div className="wrap">
        <div className="shell">
          <aside className="rail">
            <div className="rail-brand">
              <button className="back" aria-label="返回" onClick={onBack}>
                <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                  <path d="M15 18l-6-6 6-6" />
                </svg>
              </button>
              <div>
                <div className="rb-title">智能体配置</div>
                <div className="rb-sub">本地智能体控制台</div>
              </div>
            </div>
            <div className="rail-title">
              <span className="rt-no">00</span>总览
            </div>
            <button className={`rail-item plain ${view === "overview" ? "on" : ""}`} onClick={() => setView("overview")}>
              <span className="rail-ico">
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round">
                  <rect x="3" y="3" width="7" height="7" rx="1.5" />
                  <rect x="14" y="3" width="7" height="7" rx="1.5" />
                  <rect x="3" y="14" width="7" height="7" rx="1.5" />
                  <rect x="14" y="14" width="7" height="7" rx="1.5" />
                </svg>
              </span>
              <span className="txt">
                <span className="nm">总览</span>
                <span className="st">3 个智能体配置状态</span>
              </span>
            </button>
            <div className="rail-sep" />
            <div className="rail-title">
              <span className="rt-no">01</span>运行准备
            </div>
            <button className={`rail-item plain ${view === "models" ? "on" : ""}`} onClick={() => setView("models")}>
              <span className="rail-ico">
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round">
                  <path d="M12 3l8 4.5-8 4.5-8-4.5L12 3z" />
                  <path d="M4 12l8 4.5 8-4.5" />
                  <path d="M4 16.5L12 21l8-4.5" />
                </svg>
              </span>
              <span className="txt">
                <span className="nm">
                  模型库 <span className="st" style={{ display: "inline" }}>· {ai.models.length}</span>
                </span>
                <span className="st">LLM · 嵌入 · 能力自检</span>
              </span>
            </button>
            <div className="rail-sep" />
            <div className="rail-title">
              <span className="rt-no">02</span>助手配置 · 同级
            </div>
            <div className="rail-peers">
              {AGENT_KEYS.map((agent) => {
                const ready = agentReady(agent);
                const meta = AGENT_META[agent];
                const model = effectiveOf(
                  agent === "solver"
                    ? "solver-worker"
                    : agent === "research"
                      ? "research"
                      : "interview-answerer",
                );
                return (
                  <button
                    key={agent}
                    className={`rail-peer ${view === agent ? "on" : ""}`}
                    title={meta.name}
                    onClick={() => goAgent(agent)}
                  >
                    <span className="rail-ico">{meta.badge}</span>
                    <span className="pn">
                      {meta.short} <span className={`rail-dot ${ready ? "" : "off"}`} />
                    </span>
                    <span className="st">{ready ? model?.model_id ?? "就绪" : "未配置"}</span>
                  </button>
                );
              })}
            </div>
            <div className="rail-sep" />
            <div className="rail-title">
              <span className="rt-no">03</span>进阶
            </div>
            <button className={`rail-item plain ${view === "matrix" ? "on" : ""}`} onClick={() => setView("matrix")}>
              <span className="rail-ico">
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round">
                  <path d="M4 6h16M4 12h16M4 18h16M9 4v16" />
                </svg>
              </span>
              <span className="txt">
                <span className="nm">工具矩阵</span>
                <span className="st">跨助手对照开关</span>
              </span>
            </button>
            <div className="rail-win">本地配置 · 实时生效</div>
            <div className="rail-foot">
              <span>工具箱</span>
              <span>
                <b>{catalog.length}</b> 件 · <b>{groupsPresent.length}</b> 组
              </span>
            </div>
          </aside>

          <main className="main">
            {view === "overview" && (
              <section className="view on">
                <div className="view-scroll">
                  <div className="v-head">
                    <div className="badge">览</div>
                    <div>
                      <h2>总览</h2>
                      <div className="tag">3 个智能体 · 1 套公共工具箱</div>
                    </div>
                    <div className="right">
                      <span className="chip">模型库 {ai.models.length} 条</span>
                    </div>
                  </div>
                  <div className="ov-pipeline">
                    <button className="ov-node" onClick={() => setView("models")}>
                      <div className="ovn-top">
                        <span className="ovn-no">01</span>
                        <span className="ovn-k">模型库</span>
                      </div>
                      <div className="ovn-v">
                        <b>{ai.models.length}</b>
                        <small>条</small>
                      </div>
                      <div className="ovn-note">
                        {readyModels}/{ai.models.length} 已自检可用 · 点击管理模型
                      </div>
                    </button>
                    <div className="ov-conn" />
                    <div className="ov-node">
                      <div className="ovn-top">
                        <span className="ovn-no">02</span>
                        <span className="ovn-k">就绪智能体</span>
                      </div>
                      <div className="ovn-v">
                        <b>{readyAgents}</b>
                        <small>/ 3</small>
                      </div>
                      <div className={`ovn-note ${readyAgents === 3 ? "" : "warn"}`}>
                        {readyAgents === 3 ? "全部可运行" : `${3 - readyAgents} 个助手待配置`}
                      </div>
                    </div>
                    <div className="ov-conn" />
                    <button className="ov-node" onClick={() => setView("matrix")}>
                      <div className="ovn-top">
                        <span className="ovn-no">03</span>
                        <span className="ovn-k">工具开关</span>
                      </div>
                      <div className="ovn-v">
                        <b>{toolOnTotal}</b>
                        <small>次</small>
                      </div>
                      <div className="ovn-note">跨助手对照 · 点击查看矩阵</div>
                    </button>
                    <div className="ov-conn" />
                    <div className="ov-node">
                      <div className="ovn-top">
                        <span className="ovn-no">04</span>
                        <span className="ovn-k">公共工具箱</span>
                      </div>
                      <div className="ovn-v">
                        <b>{catalog.length}</b>
                        <small>件 · {groupsPresent.length} 组</small>
                      </div>
                      <div className="ovn-note">shell · read_file · apply_patch …</div>
                    </div>
                  </div>
                  <div className="agent-grid">{AGENT_KEYS.map(agentOverviewCard)}</div>
                  <div className="ov-panels">
                    <div className="ov-panel">
                      <div className="ovp-head">
                        <span className="ovp-title">模型库速览</span>
                        <span className="ovp-sub">{ai.models.length} 条</span>
                        <button className="ovp-link" onClick={() => setView("models")}>
                          管理模型库 →
                        </button>
                      </div>
                      <div className="ovp-list">
                        {ai.models.map((m) => (
                          <button className="ovm-row" key={m.id} onClick={() => setView("models")}>
                            <span className="ovm-ico">
                              {m.kind === "embedding" ? "嵌" : m.kind === "rerank" ? "排" : "聊"}
                            </span>
                            <div className="ovm-main">
                              <div className="ovm-name">
                                {m.display_name}
                                <em>{m.provider_name}</em>
                              </div>
                              <div className="ovm-meta">
                                {m.has_key ? `密钥 ${m.key_masked}` : "尚未填入 API Key"} ·{" "}
                                {m.used_by.length ? `${m.used_by.length} 个角色引用` : "尚未引用"}
                              </div>
                            </div>
                            <div className="ovm-caps">
                              {m.kind === "llm"
                                ? CAP_KEYS.map((c) => (
                                    <span key={c} className={`ovm-cap ${m.caps[c] ? "" : "off"}`}>
                                      {CAP_LABEL[c].slice(0, 1)}
                                    </span>
                                  ))
                                : (
                                  <span className="ovm-cap">{m.kind === "embedding" ? "嵌" : "排"}</span>
                                )}
                            </div>
                          </button>
                        ))}
                      </div>
                    </div>
                    <div className="ov-panel">
                      <div className="ovp-head">
                        <span className="ovp-title">工具组分布</span>
                        <span className="ovp-sub">
                          {catalog.length} 件 · {groupsPresent.length} 组
                        </span>
                        <button className="ovp-link" onClick={() => setView("matrix")}>
                          工具矩阵 →
                        </button>
                      </div>
                      <div className="ovg-list">
                        {groupsPresent.map((g) => {
                          const all = catalog.filter((t) => t.group === g);
                          const on = all.filter((t) => AGENT_KEYS.some((a) => isToolOn(toggles, a, t.name))).length;
                          const pct = all.length ? Math.round((on / all.length) * 100) : 0;
                          return (
                            <div className="ovg-row" key={g}>
                              <span className="ovg-name">{GROUP_LABEL[g] ?? g}</span>
                              <span className="ovg-bar">
                                <i style={{ width: `${pct}%` }} />
                              </span>
                              <span className="ovg-val">
                                {on}/{all.length} 件
                              </span>
                            </div>
                          );
                        })}
                      </div>
                    </div>
                  </div>
                </div>
              </section>
            )}

            {view === "models" && (
              <section className="view on">
                <div className="view-scroll">
                  <div className="v-head">
                    <div className="badge" style={{ fontFamily: "var(--sans)", fontSize: 16 }}>
                      库
                    </div>
                    <div>
                      <h2>模型库</h2>
                    </div>
                    <div className="right">
                      <button
                        className="btn primary"
                        onClick={() => openAddModal(libraryReturn?.role ?? null)}
                      >
                        ＋ 添加模型
                      </button>
                    </div>
                  </div>
                  {libraryReturn && (
                    <div className="library-return">
                      <span>
                        添加后将返回：{AGENT_META[libraryReturn.agent].name}
                        {libraryReturn.role ? ` · ${ROLE_LABEL[libraryReturn.role]}` : ""}
                      </span>
                      <span className="lr-arrow">→</span>
                      <button
                        className="lr-cancel"
                        onClick={() => {
                          setLibraryReturn(null);
                          showToast("已取消返回目标");
                        }}
                      >
                        取消
                      </button>
                    </div>
                  )}
                  <div className="model-filter-row">
                    {(
                      [
                        ["all", "全部"],
                        ["llm", "对话"],
                        ["embedding", "嵌入"],
                        ["rerank", "重排"],
                      ] as const
                    ).map(([k, label]) => (
                      <button
                        key={k}
                        className={`fchip ${modelFilter === k ? "on" : ""}`}
                        onClick={() => setModelFilter(k)}
                      >
                        {label}{" "}
                        <span style={{ opacity: 0.65, fontFamily: "var(--mono)", fontSize: 9.5 }}>
                          {modelCounts[k]}
                        </span>
                      </button>
                    ))}
                    <span className="hint" style={{ margin: "0 0 0 auto", fontSize: 10.5 }}>
                      对话 · 嵌入 · 重排统一入库管理
                    </span>
                  </div>
                  <div className="model-list">
                    {filteredModels.length === 0 && (
                      <div className="hint" style={{ margin: 0 }}>
                        该分类暂无模型。
                      </div>
                    )}
                    {filteredModels.map((m) => (
                      <div className="model-card" key={m.id}>
                        <div className="mc-main">
                          <div className="mc-line">
                            <span className="mc-name">{m.display_name}</span>
                            <span
                              className={`mc-kind ${m.kind === "embedding" ? "embed" : m.kind === "rerank" ? "rerank" : ""}`}
                            >
                              {kindLabel(m.kind)}
                            </span>
                            {m.builtin && <span className="chip push">默认</span>}
                            <span className="chip">{m.provider_name}</span>
                            <span className="mc-id">{m.model_id}</span>
                          </div>
                          <div className="mc-meta">
                            {m.has_key ? `密钥 ${m.key_masked}` : "尚未填入 API Key"}
                            {m.tested_at ? ` · 能力自检 ${m.tested_at} 通过` : " · 尚未完成能力自检"}
                          </div>
                          <div className="cap-badges">{modelCaps(m.caps, null)}</div>
                          <div className="mc-used">
                            {m.used_by.length ? (
                              m.used_by.map((r) => (
                                <span className="used-tag" key={r}>
                                  {ROLE_LABEL[r]}
                                </span>
                              ))
                            ) : (
                              <span
                                className="used-tag"
                                style={{
                                  color: "var(--text-faint)",
                                  background: "var(--card-soft)",
                                  borderColor: "var(--line)",
                                }}
                              >
                                尚未引用
                              </span>
                            )}
                          </div>
                        </div>
                        <div className="mc-actions">
                          {m.builtin ? (
                            <>
                              <button className="btn sm" onClick={() => openQuickKey(m)}>
                                填入 API Key
                              </button>
                              <button
                                className="btn sm ghost"
                                disabled={recheckingId === m.id}
                                onClick={() => void doRecheck(m)}
                              >
                                {recheckingId === m.id ? "自检中…" : "重新自检"}
                              </button>
                            </>
                          ) : (
                            <>
                              <button
                                className="btn sm ghost"
                                disabled={recheckingId === m.id}
                                onClick={() => void doRecheck(m)}
                              >
                                {recheckingId === m.id ? "自检中…" : "重新自检"}
                              </button>
                              <button className="btn sm ghost" onClick={() => void doRemove(m)}>
                                移除
                              </button>
                            </>
                          )}
                        </div>
                      </div>
                    ))}
                  </div>
                </div>
              </section>
            )}

            {view === "solver" && (
              <section className="view on">
                <div className="view-scroll steps-layout">
                  {renderAgentHeader("solver")}
                  {renderSubtabs("solver")}
                  {agentTab.solver === "model" && (
                    <div className="subpage on">
                      <div className="role-grid">
                        {renderRoleCard("solver-control")}
                        {renderRoleCard("solver-worker")}
                      </div>
                      <div>{roleBanner(["solver-control", "solver-worker"])}</div>
                      <div className="card">
                        <div className="card-head">
                          <span className="card-title">
                            <span className="num">03</span>账户余额
                          </span>
                          <button
                            className="btn sm ghost push"
                            disabled={balanceBusy}
                            onClick={() => void refreshBalance(false)}
                          >
                            刷新
                          </button>
                        </div>
                        <div className="balance">
                          <span className="val">{balance}</span>
                          <span className="at">{balanceAt}</span>
                        </div>
                        <p className="hint">
                          按当前引用的 DeepSeek 密钥查询；每 30 秒自动刷新一次，答题扣费以 DeepSeek 账单为准。
                        </p>
                      </div>
                    </div>
                  )}
                  {agentTab.solver === "thinking" && (
                    <div className="subpage on">
                      <div className="card">
                        <div className="card-head">
                          <span className="card-title">
                            <span className="num">01</span>六个作用域档位
                          </span>
                          <span className="chip push">点击即生效</span>
                        </div>
                        <div>
                          {THINKING_SCOPES.map((s) => (
                            <div className="scope" key={s.key}>
                              <div className="s-label">
                                <div className="s-name">{s.name}</div>
                                <div className="s-sub">{s.sub}</div>
                              </div>
                              <div className="seg s-ctrl">
                                {THINK_OPTIONS.map((o) => (
                                  <button
                                    key={o.v}
                                    className={`seg-item ${ai.thinking_scopes[s.key] === o.v ? "on" : ""}`}
                                    disabled={scopesBusy}
                                    onClick={() => void saveScopes(s.key, o.v)}
                                  >
                                    {o.l}
                                  </button>
                                ))}
                              </div>
                            </div>
                          ))}
                        </div>
                        <p className="scope-note">
                          六个作用域默认全部为「中」；批量与审题已相应调整预算（审题输出预算提高到能容纳思考与 JSON，批量成本会上升）。单次请求上下文固定上限 256KB，超出的历史工具输出自动丢弃。
                        </p>
                      </div>
                    </div>
                  )}
                  {agentTab.solver === "tools" && (
                    <div className="subpage on">{renderToolPanel("solver")}</div>
                  )}
                  {agentTab.solver === "student" && (
                    <div className="subpage on">
                      <div className="card">
                        <div className="card-head">
                          <span className="card-title">
                            <span className="num">01</span>学生基本信息
                          </span>
                          <span className="chip push">全局作答规则</span>
                        </div>
                        <div className="row2">
                          <div className="field">
                            <label className="label">姓名</label>
                            <input
                              className="input"
                              value={student.name}
                              placeholder="作业署名 / 文件名会用到"
                              onChange={(e) => setStudent((p) => ({ ...p, name: e.target.value }))}
                            />
                          </div>
                          <div className="field">
                            <label className="label">学号</label>
                            <input
                              className="input mono"
                              value={student.student_id}
                              onChange={(e) => setStudent((p) => ({ ...p, student_id: e.target.value }))}
                            />
                          </div>
                        </div>
                        <div className="field">
                          <label className="label">班级（可留空）</label>
                          <input
                            className="input"
                            value={student.class_name}
                            onChange={(e) => setStudent((p) => ({ ...p, class_name: e.target.value }))}
                          />
                        </div>
                        <p className="hint">
                          这些信息作为全局规则注入每次主观题作答：题目要求写学号、姓名或按姓名命名文件时原样使用，不自行编造。留空则不加这条规则。
                        </p>
                        <div className="actions">
                          <button className="btn primary" disabled={studentBusy} onClick={() => void saveStudent()}>
                            保存学生信息
                          </button>
                        </div>
                      </div>
                      <div className="card">
                        <div className="card-head">
                          <span className="card-title">
                            <span className="num">02</span>答题节奏
                          </span>
                          <span className={`chip push ${pace === "human" ? "ok" : ""}`}>
                            {pace === "fast" ? "快速" : "拟人"}
                          </span>
                        </div>
                        <div className="seg">
                          <button
                            className={`seg-item ${pace === "fast" ? "on" : ""}`}
                            onClick={() => changePace("fast")}
                          >
                            快速
                          </button>
                          <button
                            className={`seg-item ${pace === "human" ? "on" : ""}`}
                            onClick={() => changePace("human")}
                          >
                            拟人
                          </button>
                        </div>
                        <p className="hint">
                          快速间隔最短；拟人按题量拉开间隔，更接近真人节奏。立即生效，对章节测验、作业、问卷、随堂练习全部通用。
                        </p>
                      </div>
                      <div className="card">
                        <div className="card-head">
                          <span className="card-title">
                            <span className="num">03</span>题目工程
                          </span>
                          <span className="chip push">
                            {cacheUsage
                              ? `${cacheUsage.dirs} 题 · ${formatBytes(cacheUsage.bytes)}`
                              : "读取中…"}
                          </span>
                        </div>
                        <p className="hint">
                          每道题的脚本、图表、附件都放在各自的 q-&lt;题号&gt; 目录里，互不干涉。只有点下面按钮才会删，跑题过程中不会自动清理。
                        </p>
                        <div className="actions">
                          <button className="btn danger" disabled={cacheBusy} onClick={() => void clearCache()}>
                            清理题目工程
                          </button>
                        </div>
                      </div>
                    </div>
                  )}
                </div>
              </section>
            )}

            {view === "research" && (
              <section className="view on">
                <div className="view-scroll steps-layout">
                  {renderAgentHeader("research")}
                  {renderSubtabs("research")}
                  {agentTab.research === "chat" && (
                    <div className="subpage on">
                      <div className="card">
                        <div className="card-head">
                          <span className="card-title">
                            <span className="num">01</span>对话模型
                          </span>
                          <span className={`chip ${ai.role_status.research?.ready ? "ok" : "warn"} push`}>
                            <span className="dot" />
                            {ai.role_status.research?.ready ? "已配置" : "未配置"}
                          </span>
                        </div>
                        <p className="card-desc">
                          承担文献检索、计划、筛选判定与写作综合；从模型库引用，要求「文字 + 图片」双模态。
                        </p>
                        <div className="require-line" style={{ marginTop: 10 }}>
                          角色门槛：
                          <span className="cap on">文字 ✓</span>
                          <span className="cap on">图片 ✓</span>
                          <span className="cap">语音 不需要</span>
                        </div>
                        {renderCurrentModel("research")}
                        <div className="actions">
                          <button className="btn" onClick={() => setPickRole("research")}>
                            更换模型
                          </button>
                          <button
                            className="btn primary"
                            onClick={() => showToast("科研对话模型已保存")}
                          >
                            保存
                          </button>
                        </div>
                        <p className="hint">
                          科研会读取上传图片与论文图表；未通过图片自检的模型不会出现在可选列表。
                        </p>
                      </div>
                    </div>
                  )}
                  {agentTab.research === "embed" && (
                    <div className="subpage on">
                      {renderRoleCard("research-embedding")}
                      {renderRoleCard("research-rerank")}
                      <div>
                        {roleBanner(["research", "research-embedding", "research-rerank"])}
                      </div>
                    </div>
                  )}
                  {agentTab.research === "sources" && (
                    <div className="subpage on">
                      <div className="card">
                        <div className="card-head">
                          <span className="card-title">
                            <span className="num">01</span>学术平台接入
                          </span>
                          <span className="chip push">已启用 {sources.length} 个</span>
                        </div>
                        <p className="card-desc">
                          智能体检索文献时并行查询所有已启用平台。平台均为内置适配，不可删除、只能停用；停用后检索不再请求该平台。
                        </p>
                        <div>
                          {SOURCES.map((s) => {
                            const on = sources.includes(s.id);
                            return (
                              <div className="source" key={s.id}>
                                <div className="s-main">
                                  <div className="s-title">
                                    {s.name}
                                    {on && <span className="chip ok">已启用</span>}
                                  </div>
                                  <div className="s-desc">{s.desc}</div>
                                </div>
                                <button
                                  className={`toggle-lite ${on ? "" : "off"}`}
                                  disabled={sourcesBusy}
                                  onClick={() => void toggleSource(s.id)}
                                >
                                  {on ? "启用中" : "已停用"}
                                </button>
                              </div>
                            );
                          })}
                        </div>
                      </div>
                    </div>
                  )}
                  {agentTab.research === "tools" && (
                    <div className="subpage on">{renderToolPanel("research")}</div>
                  )}
                  {agentTab.research === "openapi" && (
                    <div className="subpage on">
                      <div className="card">
                        <div className="card-head">
                          <span className="card-title">
                            <span className="num">01</span>开放接口（AI 接入）
                          </span>
                          <span className={`chip ${openApi?.running ? "ok" : "warn"}`}>
                            <span className="dot" />
                            {openApi?.running ? "运行中" : "未启动"}
                          </span>
                        </div>
                        <p className="card-desc">
                          其他软件与 AI 智能体可通过本机 HTTP 接口驱动科研助手：发起对话（可带附件）、读取对话内容、完整读写会话工程文件、结构化掌控 UI。只监听 <b>127.0.0.1</b>，每个请求需带接入令牌。
                        </p>
                        <div className="field" style={{ marginTop: 12 }}>
                          <label className="label">地址</label>
                          <input className="input mono" readOnly value={openApiUrl} />
                        </div>
                        <div className="field">
                          <label className="label">接入令牌</label>
                          <div className="input-wrap">
                            <input
                              className="input mono"
                              readOnly
                              value={
                                openApi?.token
                                  ? tokenShown
                                    ? openApi.token
                                    : `${openApi.token.slice(0, 10)}****${openApi.token.slice(-4)}`
                                  : "尚未启动"
                              }
                            />
                            <button
                              className="eye"
                              aria-label="显示或隐藏令牌"
                              onClick={() => setTokenShown((v) => !v)}
                            >
                              {tokenShown ? "◌" : "◉"}
                            </button>
                          </div>
                          <p className="hint">全部端点：GET {openApiUrl}/help</p>
                        </div>
                        <div className="actions">
                          <button className="btn ghost" onClick={() => void copyToken()}>
                            复制令牌
                          </button>
                          <button className="btn" onClick={openApiDocs}>
                            查看 API 文档
                          </button>
                        </div>
                      </div>
                    </div>
                  )}
                </div>
              </section>
            )}

            {view === "interview" && (
              <section className="view on">
                <div className="view-scroll steps-layout">
                  {renderAgentHeader("interview")}
                  {renderSubtabs("interview")}
                  {agentTab.interview === "model" && (
                    <div className="subpage on">
                      <div className="role-grid">
                        {renderRoleCard("interview-coordinator")}
                        {renderRoleCard("interview-answerer")}
                      </div>
                      <div>{roleBanner(["interview-coordinator", "interview-answerer"])}</div>
                    </div>
                  )}
                  {agentTab.interview === "tools" && (
                    <div className="subpage on">{renderToolPanel("interview")}</div>
                  )}
                </div>
              </section>
            )}

            {view === "matrix" && (
              <section className="view on">
                <div className="view-scroll">
                  <div className="v-head">
                    <div className="badge" style={{ fontFamily: "var(--sans)", fontSize: 16 }}>
                      矩
                    </div>
                    <div>
                      <h2>工具矩阵</h2>
                      <div className="tag">
                        同一件工具在三个助手里的开关并排对照；改动统一保存到 AiConfig.tool_toggles
                      </div>
                    </div>
                  </div>
                  <div className="tool-toolbar">
                    <input
                      className="search"
                      value={matrixSearch}
                      placeholder="搜索工具名或说明…"
                      onChange={(e) => setMatrixSearch(e.target.value)}
                    />
                    <div className="filter-chips">
                      <button
                        className={`fchip ${matrixFilter === "all" ? "on" : ""}`}
                        onClick={() => setMatrixFilter("all")}
                      >
                        全部
                      </button>
                      {groupsPresent.map((g) => (
                        <button
                          key={g}
                          className={`fchip ${matrixFilter === g ? "on" : ""}`}
                          onClick={() => setMatrixFilter(g)}
                        >
                          {GROUP_LABEL[g] ?? g}
                        </button>
                      ))}
                    </div>
                  </div>
                  <div className="matrix-wrap">
                    <table className="matrix">
                      <thead>
                        <tr>
                          <th>工具</th>
                          {AGENT_KEYS.map((agent) => (
                            <th className="cell-center" key={agent}>
                              <div className="th-row">
                                {AGENT_META[agent].short}{" "}
                                <span className="count-chip">
                                  {enabledList(toggles, agent).length}/{catalog.length}
                                </span>
                              </div>
                              <div className="th-row" style={{ marginTop: 4 }}>
                                <button
                                  className="mini"
                                  onClick={() => setToggles((p) => ({ ...p, [agent]: null }))}
                                >
                                  默认
                                </button>
                                <button
                                  className="mini"
                                  onClick={() =>
                                    setToggles((p) => ({
                                      ...p,
                                      [agent]: catalog.map((t) => t.name),
                                    }))
                                  }
                                >
                                  全开
                                </button>
                              </div>
                            </th>
                          ))}
                        </tr>
                      </thead>
                      <tbody>
                        {(() => {
                          const search = matrixSearch.trim().toLowerCase();
                          let rendered = 0;
                          const rows: React.ReactNode[] = [];
                          for (const g of groupRows(groupsPresent, matrixFilter, catalog, search)) {
                            rendered += 1;
                            rows.push(
                              <tr className="m-group" key={`g-${g.group}`}>
                                <td colSpan={4}>
                                  {GROUP_LABEL[g.group] ?? g.group} · {g.tools.length} 件
                                </td>
                              </tr>,
                            );
                            for (const t of g.tools) {
                              rows.push(
                                <tr key={t.name}>
                                  <td>
                                    <div className="m-tool">
                                      <span className="m-name">{t.name}</span>
                                      {TOOL_BADGE[t.name] && <span className="tag">{TOOL_BADGE[t.name]}</span>}
                                    </div>
                                    <div className="m-desc">{t.description}</div>
                                  </td>
                                  {AGENT_KEYS.map((agent) => {
                                    const on = isToolOn(toggles, agent, t.name);
                                    const def = t.default_on[agent];
                                    return (
                                      <td className="cell-center" key={agent}>
                                        <button
                                          className={`switch ${on ? "on" : ""}`}
                                          role="switch"
                                          aria-checked={on}
                                          aria-label={`${agent} 的 ${t.name}`}
                                          onClick={() => toggleTool(agent, t.name)}
                                        />
                                        <div
                                          style={{
                                            fontSize: 10,
                                            color: "var(--text-faint)",
                                            fontFamily: "var(--mono)",
                                            marginTop: 3,
                                          }}
                                        >
                                          {def ? "默认开" : "默认关"}
                                          {toggles[agent] === null ? " · 默认" : ""}
                                        </div>
                                      </td>
                                    );
                                  })}
                                </tr>,
                              );
                            }
                          }
                          if (!rendered) {
                            return (
                              <tr>
                                <td
                                  colSpan={4}
                                  style={{
                                    padding: 22,
                                    textAlign: "center",
                                    color: "var(--text-faint)",
                                    fontSize: 12.5,
                                  }}
                                >
                                  没有匹配的工具
                                </td>
                              </tr>
                            );
                          }
                          return rows;
                        })()}
                      </tbody>
                    </table>
                  </div>
                  <p className="hint">
                    单元格显示「默认」表示该助手仍跟随默认规则；任意拨动一次就会转成自定义清单并按工具名保存。新增工具时旧清单不含它，按该助手默认补齐。
                  </p>
                </div>
              </section>
            )}

            <div className={`savebar ${dirtyPairs > 0 ? "show" : ""}`}>
              <span className="dirty">
                工具开关有改动 <b>{dirtyPairs}</b> 项
              </span>
              <button className="btn sm ghost" onClick={() => setShowPayload((v) => !v)}>
                查看接口载荷
              </button>
              <span className="spacer" />
              <button className="btn ghost" onClick={revertToggles}>
                还原改动
              </button>
              <button className="btn primary" disabled={savingTools} onClick={() => void saveToggles()}>
                {savingTools ? "保存中…" : "保存工具开关"}
              </button>
            </div>
            {showPayload && (
              <pre className="payload show">
                {JSON.stringify(
                  {
                    command: "save_ai_tool_toggles",
                    toggles: {
                      solver: toggles.solver,
                      research: toggles.research,
                      interview: toggles.interview,
                    },
                  },
                  null,
                  2,
                )}
              </pre>
            )}
          </main>
        </div>
      </div>

      <div className={`modal-mask ${add.open ? "show" : ""}`} onClick={(e) => { if (e.target === e.currentTarget) closeAddModal(); }}>
        <div className="modal" role="dialog" aria-modal="true" aria-label="添加模型">
          <div className="modal-head">
            <button
              className="modal-x"
              style={{ marginLeft: 0, display: add.step === "form" ? "block" : "none" }}
              aria-label="返回服务商列表"
              onClick={() =>
                setAdd((s) => ({ ...s, step: "provider", probe: null, probing: false, menuOpen: false }))
              }
            >
              ‹
            </button>
            <span className="modal-title">添加模型</span>
            <button className="modal-x" aria-label="关闭" onClick={closeAddModal}>
              ✕
            </button>
          </div>
          {add.step === "provider" && (
            <div>
              <p className="hint" style={{ margin: "0 0 10px" }}>
                选择服务商后，只需填写 API 密钥并选择模型；Base URL 已按服务商预设固定。
              </p>
              <div className="provider-grid">
                {presets.map((p) => (
                  <button className="provider-btn" key={p.id} onClick={() => chooseProvider(p)}>
                    <span className="p-logo">{p.short}</span>
                    <div>
                      <div className="p-name">{p.name}</div>
                      <div className="p-note">{p.note}</div>
                    </div>
                    <span className="p-arrow">→</span>
                  </button>
                ))}
              </div>
            </div>
          )}
          {add.step === "form" && currentAddPreset && (
            <div>
              <div className="add-provider-banner">
                <span className="apb-logo">{currentAddPreset.short}</span>
                <div className="apb-main">
                  <div className="apb-name">
                    <span>{currentAddPreset.name}</span>
                    <span className="chip push">预设</span>
                  </div>
                  <div className="apb-note">Base URL 已按预设固定，无需高级配置</div>
                </div>
              </div>
              <div className="field">
                <div className="label-row">
                  <label className="label">API 密钥</label>
                  <a
                    href="#"
                    className="field-link"
                    onClick={(e) => {
                      e.preventDefault();
                      if (currentAddPreset.key_url) void openExternalLink(currentAddPreset.key_url);
                    }}
                  >
                    获取 {currentAddPreset.name} API 密钥 →
                  </a>
                </div>
                <div className="input-wrap">
                  <input
                    className="input mono"
                    type={add.showKey ? "text" : "password"}
                    value={add.key}
                    placeholder="粘贴 API 密钥"
                    autoComplete="off"
                    onChange={(e) => setAdd((s) => ({ ...s, key: e.target.value }))}
                  />
                  <button
                    className="eye"
                    aria-label="显示或隐藏密钥"
                    onClick={() => setAdd((s) => ({ ...s, showKey: !s.showKey }))}
                  >
                    {add.showKey ? "◌" : "◉"}
                  </button>
                </div>
                <p className="hint" style={{ margin: "5px 0 0" }}>
                  密钥仅保存在本机，用于调用该服务商接口；保存前会通过自检验证是否可用。
                </p>
              </div>
              <div className="field">
                <label className="label">模型</label>
                <div className={`cmb ${add.menuOpen ? "open" : ""}`}>
                  <button
                    type="button"
                    className="cmb-trigger"
                    aria-haspopup="listbox"
                    aria-expanded={add.menuOpen}
                    onClick={() => setAdd((s) => ({ ...s, menuOpen: !s.menuOpen }))}
                  >
                    <span className="cmb-value">
                      {add.choice === "__custom__" ? (
                        <span className="cmb-label">使用其他模型（自定义 ID）</span>
                      ) : (
                        currentAddModel && (
                          <>
                            <span className="cmb-label">{currentAddModel.label}</span>
                            <span className="cmb-badges">
                              <span className={`cmb-badge ${currentAddModel.image ? "" : "off"}`}>图</span>
                              <span className={`cmb-badge ${currentAddModel.audio ? "" : "off"}`}>音</span>
                              <span className={`cmb-badge ${currentAddModel.video ? "" : "off"}`}>视</span>
                            </span>
                            <span className="cmb-id">{currentAddModel.id}</span>
                          </>
                        )
                      )}
                    </span>
                    <span className="cmb-caret">▾</span>
                  </button>
                  {add.menuOpen && (
                    <div className="cmb-menu" role="listbox">
                      {currentAddPreset.models.map((m) => (
                        <button
                          type="button"
                          key={m.id}
                          className={`cmb-item ${add.choice === m.id ? "sel" : ""}`}
                          onClick={() =>
                            setAdd((s) => ({
                              ...s,
                              choice: m.id,
                              kind: m.kind,
                              menuOpen: false,
                              probe: null,
                            }))
                          }
                        >
                          <span className="cmb-item-main">
                            <span className="cmb-item-label">{m.label}</span>
                            <span className="cmb-item-id">{m.id}</span>
                          </span>
                          <span className="cmb-badges">
                            <span className={`cmb-badge ${m.image ? "" : "off"}`}>图</span>
                            <span className={`cmb-badge ${m.audio ? "" : "off"}`}>音</span>
                            <span className={`cmb-badge ${m.video ? "" : "off"}`}>视</span>
                          </span>
                          {add.choice === m.id && <span className="cmb-check">✓</span>}
                        </button>
                      ))}
                      <button
                        type="button"
                        className={`cmb-item custom ${add.choice === "__custom__" ? "sel" : ""}`}
                        onClick={() =>
                          setAdd((s) => ({
                            ...s,
                            choice: "__custom__",
                            kind: "llm",
                            menuOpen: false,
                            probe: null,
                          }))
                        }
                      >
                        ＋ 使用其他模型
                      </button>
                    </div>
                  )}
                </div>
                <p className="hint">
                  {add.choice === "__custom__"
                    ? "填写服务商官方文档里的模型 ID，并选择它的类型；Base URL 仍沿用该服务商预设。"
                    : currentAddModel?.hint ?? ""}
                </p>
              </div>
              {add.choice === "__custom__" && (
                <>
                  <div className="field">
                    <label className="label">自定义模型 ID</label>
                    <input
                      className="input mono"
                      placeholder="例如 deepseek-flash 或 BAAI/bge-m3"
                      value={add.customId}
                      onChange={(e) => setAdd((s) => ({ ...s, customId: e.target.value, probe: null }))}
                    />
                  </div>
                  <div className="field">
                    <label className="label">模型类型</label>
                    <div className="kind-seg">
                      {(
                        [
                          ["llm", "对话 / 多模态"],
                          ["embedding", "嵌入"],
                          ["rerank", "重排"],
                        ] as const
                      ).map(([k, label]) => (
                        <button
                          type="button"
                          key={k}
                          className={add.kind === k ? "on" : ""}
                          onClick={() => setAdd((s) => ({ ...s, kind: k, probe: null }))}
                        >
                          {label}
                        </button>
                      ))}
                    </div>
                  </div>
                </>
              )}
              <div className="field">
                <label className="label">展示名称（可选）</label>
                <input
                  className="input"
                  placeholder="模型库中显示的名字，留空则使用模型名"
                  maxLength={64}
                  value={add.displayName}
                  onChange={(e) => setAdd((s) => ({ ...s, displayName: e.target.value }))}
                />
              </div>
              <div className="cap-test">
                <div className="ct-head">
                  <div className="ct-main">
                    <span className="ct-title-main">能力自检</span>
                    <span className="ct-sub">
                      保存前会发起真实最小请求，预计消耗 <b>&lt; ¥0.01</b>
                    </span>
                  </div>
                  <button className="btn sm primary" disabled={add.probing} onClick={() => void runAddProbe()}>
                    {add.probing ? "自检中…" : add.probe ? "重新自检" : "开始自检"}
                  </button>
                </div>
                {renderAddRows()}
              </div>
              {addResultNode}
              <div className="actions">
                <button
                  className="btn ghost"
                  onClick={() =>
                    setAdd((s) => ({
                      ...s,
                      key: "",
                      choice: currentAddPreset.models[0]?.id ?? "__custom__",
                      customId: "",
                      kind: currentAddPreset.models[0]?.kind ?? "llm",
                      displayName: "",
                      probe: null,
                      probing: false,
                      menuOpen: false,
                    }))
                  }
                >
                  重置表单
                </button>
                <span style={{ flex: 1 }} />
                <button
                  className="btn primary"
                  disabled={!add.probe?.ok || add.submitting || add.probing}
                  onClick={() => void submitAdd()}
                >
                  {add.submitting ? "添加中…" : "自检并添加到模型库"}
                </button>
              </div>
            </div>
          )}
        </div>
      </div>

      <div
        className={`modal-mask ${pickRole ? "show" : ""}`}
        onClick={(e) => {
          if (e.target === e.currentTarget) setPickRole(null);
        }}
      >
        <div className="modal" role="dialog" aria-modal="true" aria-label="选择模型">
          <div className="modal-head">
            <span className="modal-title">更换模型{pickRole ? ` · ${ROLE_LABEL[pickRole]}` : ""}</span>
            <button className="modal-x" aria-label="关闭" onClick={() => setPickRole(null)}>
              ✕
            </button>
          </div>
          {pickRoleMeta && (
            <div className="require-line">
              角色门槛：{pickRoleMeta.req}
            </div>
          )}
          <div className="pick-list">
            {pickModels.length === 0 && (
              <p className="hint" style={{ margin: "0 0 6px" }}>
                模型库中还没有{ROLE_KIND[pickRole ?? "research"] === "llm" ? "对话" : kindLabel(ROLE_KIND[pickRole ?? "research"])}模型，请前往模型库添加。
              </p>
            )}
            {pickModels.map((m) => {
              const missingKind = pickRole ? ROLE_KIND[pickRole] !== m.kind : false;
              const missing = pickRole ? missingCaps(pickRole, m.caps) : [];
              const noKey = !m.has_key;
              const disabled = missingKind || missing.length > 0 || noKey;
              const why = missingKind
                ? "类型不匹配"
                : missing.length
                  ? `缺少能力：${missing.map((c) => CAP_LABEL[c]).join("、")}`
                  : noKey
                    ? "尚未填入 API Key，请先在模型库启用该模型"
                    : "";
              const current = pickRole && ai.role_status[pickRole]?.effective === m.id;
              return (
                <button
                  key={m.id}
                  className="pick-item"
                  disabled={disabled || pickBusy}
                  onClick={() => pickRole && void assignRoleModel(pickRole, m)}
                >
                  <div className="pi-main">
                    <div className="pi-name">
                      {m.display_name} {current && <span className="chip ok">当前</span>}
                    </div>
                    <div className="pi-id">
                      {m.model_id} · {m.provider_name} ·{" "}
                      {m.has_key ? `密钥 ${m.key_masked}` : "未配置 Key"}
                    </div>
                    {why && <div className="pi-why">{why}</div>}
                  </div>
                  <div className="cap-badges" style={{ marginTop: 0 }}>
                    {modelCaps(m.caps, pickRole)}
                  </div>
                </button>
              );
            })}
          </div>
          <div className="actions">
            <button className="btn ghost" onClick={goModelLibraryFromPick}>
              前往模型库添加模型
            </button>
            <span style={{ flex: 1 }} />
            <button className="btn" onClick={() => setPickRole(null)}>
              取消
            </button>
          </div>
        </div>
      </div>

      <div
        className={`modal-mask ${quick && quickModel ? "show" : ""}`}
        onClick={(e) => {
          if (e.target === e.currentTarget) setQuick(null);
        }}
      >
        <div
          className="modal"
          style={{ maxWidth: 460 }}
          role="dialog"
          aria-modal="true"
          aria-label="填入 API Key"
        >
          <div className="modal-head">
            <span className="modal-title">填入 API Key{quickModel ? ` · ${quickModel.display_name}` : ""}</span>
            <button className="modal-x" aria-label="关闭" onClick={() => setQuick(null)}>
              ✕
            </button>
          </div>
          {quick && quickModel && (
            <>
              <div className="current-model" style={{ marginBottom: 12 }}>
                <div className="cm-ico">{quickModel.provider_name.slice(0, 2)}</div>
                <div className="cm-main">
                  <div className="cm-name">
                    {quickModel.display_name}{" "}
                    <span
                      className={`mc-kind ${quickModel.kind === "embedding" ? "embed" : quickModel.kind === "rerank" ? "rerank" : ""}`}
                    >
                      {kindLabel(quickModel.kind)}
                    </span>{" "}
                    <span className="chip">{quickModel.provider_name}</span>
                  </div>
                  <div className="cm-sub">{quickModel.model_id} · Base URL 按预设固定</div>
                  <div className="cm-foot">
                    <div className="cap-badges">{modelCaps(quickModel.caps, null)}</div>
                  </div>
                </div>
              </div>
              <div className="field">
                <label className="label">API Key</label>
                <div className="input-wrap">
                  <input
                    className="input mono"
                    type={quick.show ? "text" : "password"}
                    value={quick.key}
                    placeholder="粘贴该服务商的 API Key"
                    onChange={(e) => setQuick((q) => (q ? { ...q, key: e.target.value, probe: null } : q))}
                  />
                  <button
                    className="eye"
                    aria-label="显示或隐藏密钥"
                    onClick={() => setQuick((q) => (q ? { ...q, show: !q.show } : q))}
                  >
                    {quick.show ? "◌" : "◉"}
                  </button>
                </div>
                {quickPreset?.key_url && (
                  <p className="hint" style={{ textAlign: "right" }}>
                    <a
                      href="#"
                      style={{ color: "var(--jade-deep)", textDecoration: "none", fontWeight: 600 }}
                      onClick={(e) => {
                        e.preventDefault();
                        void openExternalLink(quickPreset.key_url);
                      }}
                    >
                      获取 {quickModel.provider_name} API 密钥 →
                    </a>
                  </p>
                )}
              </div>
              <div className="cap-test">
                <div className="ct-title">
                  <span>
                    {quickModel.kind === "embedding"
                      ? "最小自检：文本向量化请求"
                      : quickModel.kind === "rerank"
                        ? "最小自检：query + 文档相关性排序"
                        : "最小能力自检：文字必测 + 图片 / 语音探测"}
                  </span>
                  <button
                    className="btn sm primary"
                    disabled={quick.probing}
                    onClick={() => void runQuickProbe()}
                  >
                    {quick.probing ? "自检中…" : quick.probe ? "重新自检" : "开始自检"}
                  </button>
                </div>
                <div>
                  {quick.probing && <div className="add-result">正在发起真实最小请求，请稍候…</div>}
                  {!quick.probing && quick.probe && (
                    <div className={`add-result ${quick.probe.ok ? "ok" : "err"}`}>
                      {quick.probe.ok
                        ? `自检完成：${quick.probe.summary}（${quick.probe.duration_ms}ms）`
                        : `自检未通过：${quick.probe.summary}`}
                    </div>
                  )}
                </div>
              </div>
              <div className="actions">
                <button className="btn ghost" onClick={() => setQuick(null)}>
                  取消
                </button>
                <span style={{ flex: 1 }} />
                <button
                  className="btn primary"
                  disabled={!quick.probe?.ok || quick.submitting || quick.probing}
                  onClick={() => void submitQuickKey()}
                >
                  {quick.submitting ? "启用中…" : "自检并启用"}
                </button>
              </div>
            </>
          )}
        </div>
      </div>

      <div className={`toast ${toast ? "show" : ""}`}>{toast}</div>
    </div>
  );
}

function AddRowState({ add, cap }: { add: AddState; cap: string }) {
  if (add.probing) return <span className="cr-state">测试中…</span>;
  if (!add.probe) return <span className="cr-state">待测</span>;
  const check = add.probe.checks.find((c) => c.cap === cap);
  if (!check) {
    return (
      <span className={`cr-state ${add.probe.caps[cap as keyof ModelCaps] ? "ok" : "fail"}`}>
        {add.probe.caps[cap as keyof ModelCaps] ? "✓ 通过" : "✕ 不可用"}
      </span>
    );
  }
  return (
    <span className={`cr-state ${check.ok ? "ok" : "fail"}`} title={check.message}>
      {check.ok ? `✓ 通过 · ${check.ms}ms` : "✕ 不可用"}
    </span>
  );
}

function groupRows(
  groups: string[],
  filter: ToolFilter,
  catalog: ToolkitCatalogItem[],
  search: string,
): { group: string; tools: ToolkitCatalogItem[] }[] {
  const out: { group: string; tools: ToolkitCatalogItem[] }[] = [];
  for (const g of groups) {
    if (filter !== "all" && filter !== g) continue;
    const tools = catalog.filter(
      (t) =>
        t.group === g &&
        (!search ||
          t.name.toLowerCase().includes(search) ||
          t.description.toLowerCase().includes(search)),
    );
    if (tools.length) out.push({ group: g, tools });
  }
  return out;
}
