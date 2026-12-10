import { useEffect, useRef, useState } from "react";
import type { AgentKind, IaConfigView } from "../types";
import { iaConfigSave, iaConfigView, iaTestModel, openWebPage } from "../api";

interface Props {
  onBack: () => void;
}

/** 单个智能体的本地编辑态：apiKey 留空 = 不修改旧值 */
interface AgentForm {
  baseUrl: string;
  model: string;
  apiKey: string;
}

/** 连通测试的单次结果 */
interface TestResult {
  ok: boolean;
  text: string;
}

const KIND_META: { kind: AgentKind; title: string; hint?: string }[] = [
  {
    kind: "coordinator",
    title: "主控模型",
    hint: "主控模型需要支持音频输入（如 qwen3.8-omni-flash / qwen3-omni 系列），否则无法听语音。",
  },
  { kind: "answerer", title: "面试者模型" },
];

const EMPTY_FORM: AgentForm = { baseUrl: "", model: "", apiKey: "" };

/** 默认模型：两个智能体都指向 DashScope 的 OpenAI 兼容入口，可随意改 */
const DEFAULT_BASE_URL = "https://dashscope.aliyuncs.com/compatible-mode/v1";
const DEFAULT_COORDINATOR_MODEL = "qwen3.8-omni-flash";
const DEFAULT_ANSWERER_MODEL = "qwen3.8-omni-flash";

/**
 * 面试助手智能体配置
 *
 * 两个智能体各一套 OpenAI 兼容模型（base_url / model / key），对称两张卡：
 * - 主控：听考官语音做意图分析，必须选支持音频输入的模型；
 * - 面试者：拿主控下发的题目 + 主上下文作答，普通文本模型即可。
 * key 加密落盘、永不回传，留空保存表示保留旧值。
 */
export default function InterviewAgentSettings({ onBack }: Props) {
  const [config, setConfig] = useState<IaConfigView | null>(null);
  const [coordinator, setCoordinator] = useState<AgentForm>(EMPTY_FORM);
  const [answerer, setAnswerer] = useState<AgentForm>(EMPTY_FORM);
  const [saving, setSaving] = useState<AgentKind | null>(null);
  const [testing, setTesting] = useState<AgentKind | null>(null);
  const [testResult, setTestResult] = useState<Partial<Record<AgentKind, TestResult>>>({});
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const alive = useRef(true);

  useEffect(() => {
    alive.current = true;
    void iaConfigView()
      .then((view) => {
        if (!alive.current) return;
        setConfig(view);
        // 预填 baseUrl / model：已保存的用保存值，空的用默认值；key 永不回传
        setCoordinator((f) => ({
          ...f,
          baseUrl: view.coordinator.baseUrl || DEFAULT_BASE_URL,
          model: view.coordinator.model || DEFAULT_COORDINATOR_MODEL,
        }));
        setAnswerer((f) => ({
          ...f,
          baseUrl: view.answerer.baseUrl || DEFAULT_BASE_URL,
          model: view.answerer.model || DEFAULT_ANSWERER_MODEL,
        }));
      })
      .catch((e) => {
        if (alive.current) setError(String(e));
      });
    return () => {
      alive.current = false;
    };
  }, []);

  const forms: Record<AgentKind, AgentForm> = { coordinator, answerer };

  const patchForm = (kind: AgentKind, patch: Partial<AgentForm>) => {
    if (kind === "coordinator") setCoordinator((f) => ({ ...f, ...patch }));
    else setAnswerer((f) => ({ ...f, ...patch }));
  };

  const save = async (kind: AgentKind) => {
    const form = forms[kind];
    setSaving(kind);
    setNote(null);
    setError(null);
    try {
      const view = await iaConfigSave(kind, form.baseUrl, form.model, form.apiKey);
      if (!alive.current) return;
      setConfig(view);
      patchForm(kind, { baseUrl: view[kind].baseUrl, model: view[kind].model, apiKey: "" });
      setNote(kind === "coordinator" ? "主控模型已保存" : "面试者模型已保存");
    } catch (e) {
      if (alive.current) setError(String(e));
    } finally {
      if (alive.current) setSaving(null);
    }
  };

  const test = async (kind: AgentKind) => {
    setTesting(kind);
    setError(null);
    try {
      const text = await iaTestModel(kind);
      if (alive.current) setTestResult((m) => ({ ...m, [kind]: { ok: true, text } }));
    } catch (e) {
      if (alive.current) setTestResult((m) => ({ ...m, [kind]: { ok: false, text: String(e) } }));
    } finally {
      if (alive.current) setTesting(null);
    }
  };

  return (
    <div className="page">
      <header className="page-head">
        <button className="icon-btn" onClick={onBack} aria-label="返回智能体列表">
          ‹
        </button>
        <div className="detail-title">
          <h1 className="logo logo-sm">面试助手</h1>
          <p className="tagline">双智能体 · 各自一套 OpenAI 兼容模型</p>
        </div>
      </header>

      {error !== null && <p className="ai-err">{error}</p>}
      {note !== null && <p className="ai-ok">{note}</p>}

      {/* 快捷入口：默认指向 DashScope（阿里云百炼）的控制台，两个智能体共用 */}
      <div className="ai-actions">
        <button
          type="button"
          className="btn-ghost pad-btn"
          onClick={() =>
            void openWebPage("https://bailian.console.aliyun.com/?apiKey=1#/api-key").catch(
              (e) => setError(String(e)),
            )
          }
        >
          获取 API Key
        </button>
        <button
          type="button"
          className="btn-ghost pad-btn"
          onClick={() =>
            void openWebPage("https://charge.aliyun.com/").catch((e) => setError(String(e)))
          }
        >
          前往充值
        </button>
      </div>

      <div className="ia-config-grid">
        {KIND_META.map((meta) => {
          const view = config?.[meta.kind];
          const form = forms[meta.kind];
          const result = testResult[meta.kind];
          return (
            <div className="agent-card" key={meta.kind}>
              <div className="agent-row">
                <h3 className="ia-config-title">{meta.title}</h3>
                <span className={view?.configured ? "chip chip-ok" : "chip chip-warn"}>
                  {config === null ? "读取中…" : view?.configured ? "已配置" : "未配置"}
                </span>
              </div>
              {meta.hint !== undefined && <p className="ai-hint">{meta.hint}</p>}
              <label className="ai-label" htmlFor={`ia-base-${meta.kind}`}>
                Base URL
              </label>
              <input
                id={`ia-base-${meta.kind}`}
                className="input"
                value={form.baseUrl}
                autoComplete="off"
                spellCheck={false}
                disabled={saving === meta.kind}
                placeholder="https://api.example.com/v1"
                onChange={(e) => patchForm(meta.kind, { baseUrl: e.target.value })}
              />
              <label className="ai-label" htmlFor={`ia-model-${meta.kind}`}>
                模型名
              </label>
              <input
                id={`ia-model-${meta.kind}`}
                className="input"
                value={form.model}
                autoComplete="off"
                spellCheck={false}
                disabled={saving === meta.kind}
                placeholder={meta.kind === "coordinator" ? "如 qwen3.8-omni-flash" : "模型名称"}
                onChange={(e) => patchForm(meta.kind, { model: e.target.value })}
              />
              <label className="ai-label" htmlFor={`ia-key-${meta.kind}`}>
                API Key
              </label>
              <input
                id={`ia-key-${meta.kind}`}
                className="input pw-mask"
                type="text"
                value={form.apiKey}
                autoComplete="off"
                spellCheck={false}
                disabled={saving === meta.kind}
                placeholder={view?.configured ? "已保存，留空则不修改" : "API Key"}
                onChange={(e) => patchForm(meta.kind, { apiKey: e.target.value })}
              />
              {result !== undefined && (
                <p className={result.ok ? "ai-ok" : "ai-err"}>{result.text}</p>
              )}
              <div className="ai-actions">
                <button
                  type="button"
                  className="btn-ghost pad-btn"
                  disabled={testing === meta.kind}
                  onClick={() => void test(meta.kind)}
                >
                  {testing === meta.kind ? "测试中…" : "测试连通"}
                </button>
                <button
                  type="button"
                  className="btn-primary pad-btn"
                  disabled={
                    saving === meta.kind ||
                    form.baseUrl.trim() === "" ||
                    form.model.trim() === ""
                  }
                  onClick={() => void save(meta.kind)}
                >
                  {saving === meta.kind ? "保存中…" : "保存"}
                </button>
              </div>
              <p className="ai-hint">
                密钥加密落盘、只留在本机；保存后下一次会话生效，运行中的会话不受影响。
              </p>
            </div>
          );
        })}
      </div>
    </div>
  );
}
