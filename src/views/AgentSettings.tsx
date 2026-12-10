import { useCallback, useEffect, useState } from "react";
import type {
  AiConfigView,
  AnswerPace,
  ThinkingLevel,
  ThinkingScopes,
} from "../types";
import {
  checkAiBalance,
  clearTaskCache,
  getAiConfig,
  openWebPage,
  saveAiConfig,
  saveAiThinkingScopes,
  saveStudentProfile,
  taskCacheUsage,
  type TaskCacheUsage,
} from "../api";
import { loadPace, savePace } from "../answerPace";

interface Props {
  onBack: () => void;
}

/** 深度思考四档：关闭在最左，档位越靠右推理越久 */
const THINKING_OPTIONS: { value: ThinkingLevel; label: string }[] = [
  { value: "off", label: "关闭" },
  { value: "low", label: "低" },
  { value: "medium", label: "中" },
  { value: "high", label: "高" },
];

/** 六个作用域：批量与审题默认关闭，其余沿用原全局档位 */
const THINKING_SCOPES: { key: keyof ThinkingScopes; label: string }[] = [
  { key: "batch", label: "客观题批量" },
  { key: "objective", label: "客观题单题" },
  { key: "subjective", label: "主观题作答" },
  { key: "classify", label: "审题" },
  { key: "recheck", label: "客观题复核" },
  { key: "review", label: "主观题自检" },
];

const DEFAULT_THINKING_SCOPES: ThinkingScopes = {
  batch: "off",
  objective: "high",
  subjective: "high",
  classify: "off",
  recheck: "high",
  review: "high",
};

/** 余额自动刷新间隔：只读一个只读接口，费用可以忽略 */
const BALANCE_REFRESH_MS = 30_000;

function clockText(ms: number): string {
  return new Date(ms).toLocaleTimeString("zh-CN", { hour12: false });
}

/** 占用展示：只有 MB/KB 两种口径，够用且不会出现一长串小数 */
function sizeText(bytes: number): string {
  if (bytes >= 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)}MB`;
  if (bytes >= 1024) return `${Math.round(bytes / 1024)}KB`;
  return `${bytes}B`;
}

/**
 * 答题助手配置页
 *
 * 三个区块共用同一份 AI 配置：模型接入、学生基本信息、答题节奏。
 * 从智能体列表进入，只影响自动答题链路。
 */
export default function AgentSettings({ onBack }: Props) {
  const [ai, setAi] = useState<AiConfigView | null>(null);
  const [error, setError] = useState<string | null>(null);

  // 模型接入
  const [key, setKey] = useState("");
  const [base, setBase] = useState("");
  const [model, setModel] = useState("");
  const [savingModel, setSavingModel] = useState(false);
  const [modelNote, setModelNote] = useState<string | null>(null);

  // 余额：进入页面查一次，之后每 30 秒刷新
  const [balance, setBalance] = useState<string | null>(null);
  const [balanceAt, setBalanceAt] = useState<number | null>(null);
  const [balanceError, setBalanceError] = useState<string | null>(null);
  const [balanceBusy, setBalanceBusy] = useState(false);

  // 深度思考：六个作用域各自一档，点一下立即生效，不需要重填 Key
  const [scopes, setScopes] = useState<ThinkingScopes>(DEFAULT_THINKING_SCOPES);
  const [thinkingBusy, setThinkingBusy] = useState(false);
  const [thinkingNote, setThinkingNote] = useState<string | null>(null);

  // 学生基本信息
  const [name, setName] = useState("");
  const [studentId, setStudentId] = useState("");
  const [className, setClassName] = useState("");
  const [savingStudent, setSavingStudent] = useState(false);
  const [studentNote, setStudentNote] = useState<string | null>(null);

  const [pace, setPace] = useState<AnswerPace>(loadPace);

  // 题目工程：每题一个 q-<qid> 目录，只有用户主动点清理才删
  const [usage, setUsage] = useState<TaskCacheUsage | null>(null);
  const [clearing, setClearing] = useState(false);
  const [cacheNote, setCacheNote] = useState<string | null>(null);

  const refreshUsage = useCallback(async () => {
    try {
      setUsage(await taskCacheUsage());
    } catch (e) {
      setCacheNote(String(e));
    }
  }, []);

  useEffect(() => {
    void refreshUsage();
  }, [refreshUsage]);

  useEffect(() => {
    let alive = true;
    void getAiConfig()
      .then((view) => {
        if (!alive) return;
        setAi(view);
        setBase(view.base_url);
        setModel(view.model);
        setScopes(view.thinking_scopes);
        setName(view.student.name);
        setStudentId(view.student.student_id);
        setClassName(view.student.class_name);
      })
      .catch((e) => {
        if (alive) setError(String(e));
      });
    return () => {
      alive = false;
    };
  }, []);

  /** 余额查询：Key 无效/欠费在这一步就能看出来，不用等到答题失败 */
  const refreshBalance = useCallback(async () => {
    setBalanceBusy(true);
    setBalanceError(null);
    try {
      setBalance(await checkAiBalance());
      setBalanceAt(Date.now());
    } catch (e) {
      setBalance(null);
      setBalanceError(String(e));
    } finally {
      setBalanceBusy(false);
    }
  }, []);

  useEffect(() => {
    if (ai === null || !ai.configured) return;
    void refreshBalance();
    const timer = window.setInterval(() => void refreshBalance(), BALANCE_REFRESH_MS);
    return () => window.clearInterval(timer);
    // ai 每次保存后都是新对象：保存完自然重新拉一次余额
  }, [ai, refreshBalance]);

  const submitModel = async () => {
    setSavingModel(true);
    setError(null);
    setModelNote(null);
    try {
      const view = await saveAiConfig(key, base, model);
      setAi(view);
      setKey("");
      setModelNote("已保存");
    } catch (e) {
      setError(String(e));
    } finally {
      setSavingModel(false);
    }
  };

  const submitStudent = async () => {
    setSavingStudent(true);
    setError(null);
    setStudentNote(null);
    try {
      setAi(await saveStudentProfile(name, studentId, className));
      setStudentNote("已保存，之后所有自动答题都会带上这些信息");
    } catch (e) {
      setError(String(e));
    } finally {
      setSavingStudent(false);
    }
  };

  const pickPace = (next: AnswerPace) => {
    setPace(next);
    savePace(next);
  };

  /** 换某一作用域的档位立即落盘：智能体按配置指纹重建，下一题就生效 */
  const pickScope = async (key: keyof ThinkingScopes, next: ThinkingLevel) => {
    if (scopes[key] === next || thinkingBusy) return;
    const previous = scopes;
    const updated = { ...scopes, [key]: next };
    setScopes(updated);
    setThinkingBusy(true);
    setThinkingNote(null);
    try {
      setAi(await saveAiThinkingScopes(updated));
      setThinkingNote("已生效，下一题开始使用该档位");
    } catch (e) {
      setScopes(previous);
      setError(String(e));
    } finally {
      setThinkingBusy(false);
    }
  };

  const clearCache = async () => {
    setClearing(true);
    setCacheNote(null);
    try {
      setCacheNote(await clearTaskCache());
    } catch (e) {
      setCacheNote(String(e));
    } finally {
      setClearing(false);
      void refreshUsage();
    }
  };

  return (
    <div className="page">
      <header className="page-head">
        <button className="icon-btn" onClick={onBack} aria-label="返回智能体列表">
          ‹
        </button>
        <div className="detail-title">
          <h1 className="logo logo-sm">答题助手</h1>
          <p className="tagline">一次配置，作用于全部自动答题</p>
        </div>
      </header>

      {error !== null && <p className="ai-err">{error}</p>}

      <section className="platform-section">
        <p className="section-label">模型接入</p>
        <div className="agent-card">
          <div className="agent-row">
            <span className={ai?.configured ? "chip chip-ok" : "chip chip-warn"}>
              {ai === null
                ? "读取中…"
                : ai.configured
                  ? `已接入 · ${ai.model}`
                  : "未接入"}
            </span>
            {ai?.configured && <span className="ai-hint">Key {ai.api_key_masked}</span>}
          </div>

          <label className="ai-label" htmlFor="agent-key">
            DeepSeek API Key
          </label>
          <input
            id="agent-key"
            className="input pw-mask"
            type="text"
            autoComplete="off"
            spellCheck={false}
            placeholder={ai?.api_key_masked || "sk-..."}
            value={key}
            disabled={savingModel}
            onChange={(e) => setKey(e.target.value)}
          />
          <p className="ai-hint">
            Key 只写入本机配置文件，不会上传到青签服务器；题目与题面图片会直接发给 DeepSeek。
            Key 不回显，修改 Base URL 或模型时也要重新填写一次。
          </p>

          <label className="ai-label" htmlFor="agent-base">
            Base URL
          </label>
          <input
            id="agent-base"
            className="input"
            value={base}
            disabled={savingModel}
            placeholder="https://api.deepseek.com"
            onChange={(e) => setBase(e.target.value)}
          />
          <label className="ai-label" htmlFor="agent-model">
            模型
          </label>
          <input
            id="agent-model"
            className="input"
            value={model}
            disabled={savingModel}
            placeholder="deepseek-flash"
            onChange={(e) => setModel(e.target.value)}
          />

          {modelNote !== null && <p className="ai-ok">{modelNote}</p>}

          <div className="ai-actions">
            <button
              type="button"
              className="btn-ghost pad-btn"
              onClick={() =>
                void openWebPage("https://platform.deepseek.com/api_keys").catch((e) =>
                  setError(String(e)),
                )
              }
            >
              获取 API KEY
            </button>
            <button
              type="button"
              className="btn-primary pad-btn"
              disabled={savingModel || key.trim().length === 0}
              onClick={() => void submitModel()}
            >
              {savingModel ? "验证中…" : "保存"}
            </button>
          </div>
        </div>
      </section>

      <section className="platform-section">
        <p className="section-label">深度思考</p>
        <div className="agent-card">
          {THINKING_SCOPES.map((scope) => (
            <div className="thinking-scope" key={scope.key}>
              <div className="thinking-scope-head">
                <span className="ai-label">{scope.label}</span>
                <span className="ai-hint">
                  {scopes[scope.key] === "off" ? "不思考" : "先推理"}
                </span>
              </div>
              <div className="pad-seg">
                {THINKING_OPTIONS.map((item) => (
                  <button
                    key={item.value}
                    type="button"
                    className={`pad-seg-item${
                      scopes[scope.key] === item.value ? " is-on" : ""
                    }`}
                    disabled={thinkingBusy}
                    onClick={() => void pickScope(scope.key, item.value)}
                  >
                    {item.label}
                  </button>
                ))}
              </div>
            </div>
          ))}
          <p className="ai-hint">
            批量与审题默认关闭：批量开高会显著变慢、变贵；审题只有 48~64 token
            输出预算，开思考会让正文为空。单次请求上下文固定上限 256KB，超出的历史工具输出会被自动丢弃。
          </p>
          {thinkingNote !== null && <p className="ai-ok">{thinkingNote}</p>}
          <p className="ai-hint">
            网关不支持思考时会自动降级为不思考，界面不做降级提示；需要确认是否被降级，
            查日志事件 ai.thinking.fallback。
          </p>
        </div>
      </section>

      <section className="platform-section">
        <p className="section-label">剩余余额</p>
        <div className="agent-card">
          {ai !== null && !ai.configured ? (
            <p className="ai-hint">接入模型后这里显示 DeepSeek 账户余额</p>
          ) : (
            <>
              <div className="agent-balance">
                <span className="agent-balance-num">{balanceBusy && balance === null ? "查询中…" : (balance ?? "—")}</span>
                {balanceAt !== null && (
                  <span className="agent-balance-time">{clockText(balanceAt)} 更新</span>
                )}
              </div>
              {balanceError !== null && <p className="ai-err">{balanceError}</p>}
              <div className="ai-actions">
                <button
                  type="button"
                  className="btn-ghost pad-btn"
                  disabled={balanceBusy}
                  onClick={() => void refreshBalance()}
                >
                  {balanceBusy ? "查询中…" : "刷新余额"}
                </button>
              </div>
              <p className="ai-hint">每 30 秒自动刷新一次；答题扣费以 DeepSeek 账单为准。</p>
            </>
          )}
        </div>
      </section>

      <section className="platform-section">
        <p className="section-label">学生信息</p>
        <div className="agent-card">
          <label className="ai-label" htmlFor="agent-name">
            姓名
          </label>
          <input
            id="agent-name"
            className="input"
            value={name}
            disabled={savingStudent}
            placeholder="填了之后作业里的署名/文件名会用它"
            onChange={(e) => setName(e.target.value)}
          />
          <label className="ai-label" htmlFor="agent-sid">
            学号
          </label>
          <input
            id="agent-sid"
            className="input"
            value={studentId}
            disabled={savingStudent}
            placeholder="例如 2023001"
            onChange={(e) => setStudentId(e.target.value)}
          />
          <label className="ai-label" htmlFor="agent-class">
            班级（可留空）
          </label>
          <input
            id="agent-class"
            className="input"
            value={className}
            disabled={savingStudent}
            placeholder="例如 计算机 2301"
            onChange={(e) => setClassName(e.target.value)}
          />
          <p className="ai-hint">
            这些信息作为全局规则注入每一次主观题作答：题目要求写学号、姓名或按姓名命名文件时，
            会原样使用，不会再自行编造。留空则不加这条规则。
          </p>
          {studentNote !== null && <p className="ai-ok">{studentNote}</p>}
          <div className="ai-actions">
            <button
              type="button"
              className="btn-primary pad-btn"
              disabled={savingStudent}
              onClick={() => void submitStudent()}
            >
              {savingStudent ? "保存中…" : "保存学生信息"}
            </button>
          </div>
        </div>
      </section>

      <section className="platform-section">
        <p className="section-label">答题节奏</p>
        <div className="agent-card">
          <div className="pad-seg">
            <button
              type="button"
              className={`pad-seg-item${pace === "fast" ? " is-on" : ""}`}
              onClick={() => pickPace("fast")}
            >
              快速
            </button>
            <button
              type="button"
              className={`pad-seg-item${pace === "human" ? " is-on" : ""}`}
              onClick={() => pickPace("human")}
            >
              拟人
            </button>
          </div>
          <p className="ai-hint">
            快速间隔最短；拟人按题量拉开间隔，更接近真人节奏。设置立即生效，对章节测验、
            作业、问卷、随堂练习的全部自动答题通用。
          </p>
        </div>
      </section>

      <section className="platform-section">
        <p className="section-label">题目工程</p>
        <div className="agent-card">
          <div className="agent-row">
            <span className="chip chip-ok">
              {usage === null
                ? "统计中…"
                : `${usage.dirs} 题 · ${sizeText(usage.bytes)}`}
            </span>
          </div>
          <p className="ai-hint">
            每道题的脚本、图表、附件都放在各自的 q-&lt;题号&gt; 目录里，互不干扰。
            只有点下面这个按钮才会删；跑题过程中不会自动清理。
          </p>
          <div className="ai-actions">
            <button
              type="button"
              className="btn-primary pad-btn"
              disabled={clearing}
              onClick={() => void clearCache()}
            >
              {clearing ? "清理中…" : "清理题目工程"}
            </button>
          </div>
          {cacheNote !== null && <p className="ai-hint">{cacheNote}</p>}
        </div>
      </section>
    </div>
  );
}
