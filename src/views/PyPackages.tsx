import { useCallback, useEffect, useRef, useState } from "react";
import {
  pythonEnv,
  researchModInstall,
  researchModLogs,
  researchModRemove,
  researchModStatus,
  researchModStop,
  type PyEnvView,
} from "../api";
import type { ResearchModEvent, ResearchModStatus } from "../types";

interface Props {
  onBack: () => void;
}

/** 占用展示：与智能体配置页同一口径，MB/KB 两种就够 */
function sizeText(bytes: number): string {
  if (bytes >= 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)}MB`;
  if (bytes >= 1024) return `${Math.round(bytes / 1024)}KB`;
  return `${bytes}B`;
}

function formatBytes(n: number): string {
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  if (n >= 1024) return `${(n / 1024).toFixed(0)} KB`;
  return `${n} B`;
}

/**
 * 包管理（仅桌面端）
 *
 * 展示智能体做题用的那份共享依赖目录：装一次，之后每道题都能 import。
 * 模块管理收拢大体积第三方工具链（Lean 4 等，数据走 research_mod_* 通道）。
 * 安卓没有这个目录（依赖随 APK 打包），所以 `python_env` 返回 null 时
 * 显示不可用。
 */
export default function PyPackages({ onBack }: Props) {
  const [env, setEnv] = useState<PyEnvView | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [pkgsOpen, setPkgsOpen] = useState(true);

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

  // 模块管理状态（自科研助手设置页迁入，research_mod_* 通道不变）
  const [mods, setMods] = useState<ResearchModStatus[]>([]);
  const [installing, setInstalling] = useState<string | null>(null);
  const [progress, setProgress] = useState<{ received: number; total: number | null } | null>(null);
  const [stage, setStage] = useState<string | null>(null);
  const [modLogs, setModLogs] = useState<string[]>([]);
  const [showLogs, setShowLogs] = useState<string | null>(null);
  const [modNote, setModNote] = useState<string | null>(null);
  const [modError, setModError] = useState<string | null>(null);
  const logEndRef = useRef<HTMLDivElement | null>(null);
  const modAlive = useRef(true);

  const refreshMods = () => {
    void researchModStatus()
      .then((s) => {
        if (modAlive.current) setMods(s);
      })
      .catch(() => {});
  };

  useEffect(() => {
    modAlive.current = true;
    refreshMods();
    return () => {
      modAlive.current = false;
    };
  }, []);

  const onModEvent = (ev: ResearchModEvent) => {
    if (!modAlive.current) return;
    switch (ev.type) {
      case "Stage":
        setStage(ev.stage);
        break;
      case "Progress":
        setProgress({ received: ev.received, total: ev.total });
        break;
      case "Log":
        setModLogs((prev) => [...prev.slice(-300), ev.line]);
        break;
      case "Done":
        setInstalling(null);
        setProgress(null);
        setStage(null);
        setModNote(`模块安装完成 v${ev.version}`);
        refreshMods();
        break;
      case "Error":
        setInstalling(null);
        setProgress(null);
        setStage(null);
        setModError(ev.message);
        refreshMods();
        break;
    }
  };

  const installMod = (name: string) => {
    setModNote(null);
    setModError(null);
    setInstalling(name);
    setProgress({ received: 0, total: null });
    setStage("download");
    setShowLogs(name);
    void researchModLogs(name)
      .then((l) => {
        if (modAlive.current) setModLogs(l);
      })
      .catch(() => {});
    void researchModInstall(name, onModEvent).catch((e) => {
      setInstalling(null);
      setProgress(null);
      setStage(null);
      setModError(String(e));
    });
  };

  const stopInstall = (name: string) => {
    void researchModStop(name).catch(() => {});
  };

  const removeMod = (name: string) => {
    setModNote(null);
    setModError(null);
    void researchModRemove(name)
      .then(() => {
        setModNote("模块已卸载");
        refreshMods();
      })
      .catch((e) => setModError(String(e)));
  };

  useEffect(() => {
    const el = logEndRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [modLogs]);

  const packages = env?.packages ?? [];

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

      <section className="agent-card">
        <button type="button" className="pkg-panel-head" onClick={() => setPkgsOpen((v) => !v)}>
          <span className={packages.length > 0 ? "chip chip-ok" : "chip"}>
            {loading
              ? "读取中…"
              : env === null
                ? "仅桌面端可用"
                : `已装 ${packages.length} 个 · ${sizeText(env.total_bytes)}`}
          </span>
          <span className={pkgsOpen ? "pkg-chevron open" : "pkg-chevron"}>▾</span>
        </button>
        {pkgsOpen && (
          <div className="pkg-panel-body">
            {packages.length === 0 && !loading && env !== null && (
              <p className="ai-hint">还没有装任何第三方库。</p>
            )}
            {packages.map((item) => (
              <div className="pkg-row" key={item.name}>
                <span className="pkg-name">{item.name}</span>
                <span className="pkg-version">{item.version}</span>
              </div>
            ))}
            {env !== null && <p className="ai-hint">目录 {env.path}</p>}
          </div>
        )}
      </section>

      <section className="agent-card">
        <div className="agent-row">
          <h3 className="ia-config-title">模块管理</h3>
          <span className="chip chip-ok">按需热安装</span>
        </div>
        <p className="ai-hint">
          大体积第三方工具链不随安装包分发，使用时自动下载安装到本软件安装目录的
          mod 文件夹。卸载软件时可选择是否连模块一起删除。
        </p>
        {mods.map((m) => (
          <div className="research-mod" key={m.name}>
            <div className="agent-row">
              <div>
                <p className="research-mod-name">{m.title}</p>
                <p className="research-mod-meta">
                  最新 v{m.latest_version} · 约 {m.size_hint_mb}MB · 安装目录 mod/{m.name}/
                </p>
              </div>
              {installing === m.name ? (
                <button type="button" className="btn-primary pad-btn research-mod-btn" onClick={() => stopInstall(m.name)}>
                  取消
                </button>
              ) : m.installed ? (
                <button
                  type="button"
                  className="btn-primary pad-btn research-mod-btn research-mod-remove"
                  onClick={() => removeMod(m.name)}
                >
                  卸载
                </button>
              ) : (
                <button type="button" className="btn-primary pad-btn research-mod-btn" onClick={() => installMod(m.name)}>
                  安装
                </button>
              )}
            </div>
            <p className="ai-hint">
              {installing === m.name
                ? stage === "extract"
                  ? "解压中…（zip CRC 校验随解压进行）"
                  : stage === "verify"
                    ? "自检中…"
                    : "下载中…"
                : m.installed
                  ? `已安装 v${m.installed_version ?? "?"}`
                  : "未安装"}
            </p>
            {installing === m.name && progress !== null && (
              <div className="research-mod-progress">
                <div
                  className="research-mod-bar"
                  style={{
                    width:
                      progress.total !== null && progress.total > 0
                        ? `${Math.min(100, (progress.received / progress.total) * 100).toFixed(1)}%`
                        : "35%",
                    animation:
                      progress.total === null
                        ? "research-indeterminate 1.2s ease-in-out infinite alternate"
                        : undefined,
                  }}
                />
                <span className="research-mod-progress-text">
                  {formatBytes(progress.received)}
                  {progress.total !== null ? ` / ${formatBytes(progress.total)}` : ""}
                </span>
              </div>
            )}
            <button
              type="button"
              className="research-mod-logs-toggle"
              onClick={() => {
                if (showLogs === m.name) {
                  setShowLogs(null);
                } else {
                  setShowLogs(m.name);
                  void researchModLogs(m.name)
                    .then((l) => {
                      if (modAlive.current) setModLogs(l);
                    })
                    .catch(() => {});
                }
              }}
            >
              {showLogs === m.name ? "收起日志" : "查看安装日志"}
            </button>
            {showLogs === m.name && (
              <div className="research-mod-log" ref={logEndRef}>
                {modLogs.length === 0 ? (
                  <p className="research-mod-log-empty">暂无日志</p>
                ) : (
                  modLogs.map((l, i) => (
                    <p className="research-mod-log-line" key={i}>
                      {l}
                    </p>
                  ))
                )}
              </div>
            )}
          </div>
        ))}
        {modNote !== null && <p className="ai-ok">{modNote}</p>}
        {modError !== null && <p className="ai-err">{modError}</p>}
      </section>
    </div>
  );
}
