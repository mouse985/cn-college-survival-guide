import { useCallback, useEffect, useState } from "react";
import {
  installPythonPackages,
  pythonEnv,
  runPythonEnvCommand,
  uninstallPythonPackage,
  type PyEnvView,
} from "../api";

interface Props {
  onBack: () => void;
}

/** 终端输出最多留多少行：pip 的输出很长，全留在内存里没有意义 */
const TERM_LINES = 400;

/** 占用展示：与智能体配置页同一口径，MB/KB 两种就够 */
function sizeText(bytes: number): string {
  if (bytes >= 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)}MB`;
  if (bytes >= 1024) return `${Math.round(bytes / 1024)}KB`;
  return `${bytes}B`;
}

/**
 * 包管理（仅桌面端）
 *
 * 管理的是智能体做题时用的那份共享依赖：装一次，之后每道题都能 import，
 * 不会再出现「每做一题重新下载环境」。入口和平台、工具同级，但安卓没有
 * 这个目录（依赖随 APK 打包），所以 `python_env` 返回 null 时整页不显示入口。
 */
export default function PyPackages({ onBack }: Props) {
  const [env, setEnv] = useState<PyEnvView | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [input, setInput] = useState("");
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<string | null>(null);

  // 终端：一次性命令，输出累积在页面里
  const [command, setCommand] = useState("");
  const [lines, setLines] = useState<string[]>([
    "共享依赖环境已激活：python 指向随包解释器，pip 装进本目录。",
  ]);
  const [running, setRunning] = useState(false);
  const [history, setHistory] = useState<string[]>([]);
  const [histIndex, setHistIndex] = useState(-1);

  const refresh = useCallback(async () => {
    try {
      setEnv(await pythonEnv());
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const install = async () => {
    const packages = input
      .split(/[\s,，]+/)
      .map((item) => item.trim())
      .filter((item) => item.length > 0);
    if (packages.length === 0) return;
    setBusy(true);
    setNote(null);
    setError(null);
    try {
      await installPythonPackages(packages);
      setNote(`已安装：${packages.join("、")}`);
      setInput("");
      await refresh();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (name: string) => {
    if (!confirm(`卸载 ${name}？依赖它的题目下次会重新安装。`)) return;
    setBusy(true);
    setNote(null);
    setError(null);
    try {
      await uninstallPythonPackage(name);
      setNote(`已卸载：${name}`);
      await refresh();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const packages = env?.packages ?? [];

  const append = (chunk: string[]) => {
    setLines((prev) => [...prev, ...chunk].slice(-TERM_LINES));
  };

  const runCommand = async () => {
    const raw = command.trim();
    if (raw.length === 0 || running) return;
    setCommand("");
    setHistIndex(-1);
    setHistory((prev) => [...prev, raw]);
    append([`(pyenv) ${raw}`]);
    setRunning(true);
    try {
      const out = await runPythonEnvCommand(raw);
      const chunk: string[] = [];
      if (out.stdout.trim().length > 0) chunk.push(out.stdout.trimEnd());
      if (out.stderr.trim().length > 0) chunk.push(out.stderr.trimEnd());
      if (out.code !== 0) chunk.push(`[退出码 ${out.code}]`);
      if (chunk.length === 0) chunk.push("[无输出]");
      append(chunk);
      // pip install 之后已装列表要跟着变，否则用户看不到刚装的包
      await refresh();
    } catch (e) {
      append([String(e)]);
    } finally {
      setRunning(false);
    }
  };

  /** 上下方向键翻历史命令，和真实终端一致 */
  const recall = (step: -1 | 1) => {
    if (history.length === 0) return;
    const next =
      histIndex < 0
        ? history.length - 1
        : Math.min(history.length - 1, Math.max(0, histIndex + step));
    setHistIndex(next);
    setCommand(history[next]);
  };

  return (
    <div className="page">
      <header className="page-head">
        <button className="icon-btn" onClick={onBack} aria-label="返回平台列表">
          ‹
        </button>
        <div className="detail-title">
          <h1 className="logo logo-sm">包管理</h1>
          <p className="tagline">智能体做题用的共享依赖，装一次全局复用</p>
        </div>
      </header>

      {error !== null && <p className="ai-err">{error}</p>}

      <section className="platform-section">
        <p className="section-label">安装依赖</p>
        <div className="agent-card">
          <div className="agent-row">
            <span className={packages.length > 0 ? "chip chip-ok" : "chip"}>
              {loading
                ? "读取中…"
                : env === null
                  ? "仅桌面端可用"
                  : `已装 ${packages.length} 个 · ${sizeText(env.total_bytes)}`}
            </span>
          </div>

          <label className="ai-label" htmlFor="pkg-input">
            包名
          </label>
          <input
            id="pkg-input"
            className="input"
            value={input}
            disabled={busy || env === null}
            spellCheck={false}
            placeholder="scipy、scikit-learn、openpyxl==3.1.5（可多个）"
            onChange={(e) => setInput(e.target.value)}
          />
          <p className="ai-hint">
            只接受二进制 wheel。已经装过的包直接复用，不会重复下载；这里装的包，智能体下一轮
            run_python 就能 import。
          </p>

          {note !== null && <p className="ai-ok">{note}</p>}

          <div className="ai-actions">
            <button
              type="button"
              className="btn-primary pad-btn"
              disabled={busy || env === null || input.trim().length === 0}
              onClick={() => void install()}
            >
              {busy ? "处理中…" : "安装"}
            </button>
          </div>

          {env !== null && <p className="ai-hint">目录：{env.path}</p>}
        </div>
      </section>

      <section className="platform-section">
        <p className="section-label">终端</p>
        <div className="agent-card">
          <p className="ai-hint">
            已在共享依赖环境里：可以直接 pip install、python xxx.py；这里装的包回到做题立刻可用。
          </p>
          <pre className="pkg-term">{lines.join("\n")}</pre>
          <div className="pkg-term-line">
            <span className="pkg-term-prompt">(pyenv)</span>
            <input
              className="input pkg-term-input"
              value={command}
              disabled={running}
              spellCheck={false}
              autoComplete="off"
              placeholder="pip install scipy"
              onChange={(e) => setCommand(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  void runCommand();
                } else if (e.key === "ArrowUp") {
                  e.preventDefault();
                  recall(-1);
                } else if (e.key === "ArrowDown") {
                  e.preventDefault();
                  recall(1);
                }
              }}
            />
          </div>
          <div className="ai-actions">
            <button
              type="button"
              className="btn-primary pad-btn"
              disabled={running || command.trim().length === 0}
              onClick={() => void runCommand()}
            >
              {running ? "执行中…" : "执行"}
            </button>
          </div>
        </div>
      </section>

      <section className="platform-section">
        <p className="section-label">已安装</p>
        <div className="agent-card">
          {loading ? (
            <p className="ai-hint">读取中…</p>
          ) : packages.length === 0 ? (
            <p className="ai-hint">
              还没有装任何第三方库。pip 装包时带进来的依赖也会出现在这里。
            </p>
          ) : (
            packages.map((item) => (
              <div className="pkg-row" key={item.name}>
                <div className="pkg-meta">
                  <span className="pkg-name">{item.name}</span>
                  <span className="pkg-version">{item.version}</span>
                </div>
                <button
                  type="button"
                  className="btn-ghost pkg-btn"
                  disabled={busy}
                  onClick={() => void remove(item.name)}
                >
                  卸载
                </button>
              </div>
            ))
          )}
        </div>
      </section>
    </div>
  );
}
