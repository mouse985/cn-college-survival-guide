import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { isAndroidClient } from "../api";
import {
  netblockAdd,
  netblockListInstalled,
  netblockListProcesses,
  netblockPickExe,
  netblockRelaunchElevated,
  netblockRemove,
  netblockRules,
  netblockStatus,
  netblockToggle,
} from "./netblockApi";
import { confirmDialog } from "../dialog";
import type {
  NetBlockApp,
  NetBlockEntry,
  NetBlockProcess,
  NetBlockStatus,
} from "./netblockApi";
import "./netblock.css";

interface Props {
  onBack: () => void;
}

/** 左栏三个程序来源 */
type SourceTab = "processes" | "installed" | "manual";

/** 任务管理器式分组：同名进程合并为一行，展开看各路径实例 */
interface ProcGroup {
  name: string;
  system: boolean;
  instances: number;
  /** 同名下不同的 exe 路径（null = 路径不可读的受保护实例） */
  variants: { path: string | null; pid: number; instances: number }[];
}

/**
 * 禁网工具页。
 *
 * 左栏选程序（运行中进程 / 已安装程序 / 手动选 exe），右栏是已禁网清单。
 * 每条规则带热开关（暂停 / 恢复，瞬时生效）与移除按钮；规则本体在
 * Windows 防火墙里，只匹配单个 exe 路径，不影响系统与其它程序的网络。
 * 权限边界：浏览进程与清单不需要管理员（与任务管理器一致），
 * 只有写入 / 开关 / 删除规则需要管理员——点「禁网」时若无权限，
 * 弹层内直接给一键提权重启。
 */
export default function NetBlock({ onBack }: Props) {
  const [status, setStatus] = useState<NetBlockStatus | null>(null);
  const [rules, setRules] = useState<NetBlockEntry[]>([]);
  const [tab, setTab] = useState<SourceTab>("processes");
  const [processes, setProcesses] = useState<NetBlockProcess[] | null>(null);
  const [installed, setInstalled] = useState<NetBlockApp[] | null>(null);
  const [keyword, setKeyword] = useState("");
  const [manualPath, setManualPath] = useState<string | null>(null);
  /** 待确认禁网的程序：name + path，弹确认层 */
  const [pending, setPending] = useState<{ name: string; path: string } | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  /** 展开同名分组的行（存分组名小写） */
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const loadedOnce = useRef(false);

  const elevated = status?.elevated === true;

  const refresh = useCallback(async () => {
    try {
      const [st, list] = await Promise.all([netblockStatus(), netblockRules()]);
      setStatus(st);
      setRules(list);
    } catch (e) {
      setError(String(e));
    }
  }, []);

  useEffect(() => {
    if (loadedOnce.current) return;
    loadedOnce.current = true;
    void refresh();
  }, [refresh]);

  // 进入页面就枚举进程（浏览不需要管理员，与任务管理器一致）
  useEffect(() => {
    if (processes !== null) return;
    netblockListProcesses()
      .then(setProcesses)
      .catch((e) => setError(String(e)));
  }, [processes]);

  // 切到已安装 Tab 时懒加载
  useEffect(() => {
    if (tab !== "installed" || installed !== null) return;
    setBusy(true);
    netblockListInstalled()
      .then(setInstalled)
      .catch((e) => setError(String(e)))
      .finally(() => setBusy(false));
  }, [tab, installed]);

  const runAction = useCallback(
    async (action: () => Promise<void>, okText: string) => {
      setBusy(true);
      setError(null);
      try {
        await action();
        setToast(okText);
        await refresh();
      } catch (e) {
        setError(String(e));
      } finally {
        setBusy(false);
      }
    },
    [refresh],
  );

  const doBlock = (name: string, path: string) => {
    setPending(null);
    void runAction(
      () => netblockAdd(path, name).then(() => undefined),
      `已禁止 ${name || path} 联网`,
    );
  };

  const doToggle = (entry: NetBlockEntry) => {
    void runAction(
      () => netblockToggle(entry.id, !entry.enabled),
      entry.enabled ? `已暂停 ${entry.name} 的禁网规则，网络已恢复` : `已恢复阻断 ${entry.name}`,
    );
  };

  const doRemove = async (entry: NetBlockEntry) => {
    const ok = await confirmDialog({
      title: "移除禁网规则",
      message: `移除 ${entry.name} 的禁网规则？该程序将恢复联网。`,
      confirmText: "移除",
      danger: true,
    });
    if (!ok) return;
    void runAction(
      () => netblockRemove(entry.id),
      `已移除 ${entry.name} 的规则，程序联网完全恢复`,
    );
  };

  const pickExe = async () => {
    setError(null);
    try {
      const picked = await netblockPickExe();
      if (picked !== null) setManualPath(picked);
    } catch (e) {
      setError(String(e));
    }
  };

  const toggleGroup = (key: string) => {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(key)) {
        next.delete(key);
      } else {
        next.add(key);
      }
      return next;
    });
  };

  const kw = keyword.trim().toLowerCase();

  /** 按名称分组 → 任务管理器式树；普通应用在前，Windows 进程垫底 */
  const procGroups = useMemo<ProcGroup[]>(() => {
    const map = new Map<string, ProcGroup>();
    for (const p of processes ?? []) {
      if (
        kw !== "" &&
        !p.name.toLowerCase().includes(kw) &&
        !(p.path ?? "").toLowerCase().includes(kw)
      ) {
        continue;
      }
      const key = p.name.toLowerCase();
      let group = map.get(key);
      if (group === undefined) {
        group = { name: p.name, system: p.system, instances: 0, variants: [] };
        map.set(key, group);
      }
      group.instances += p.instances;
      group.system = group.system && p.system;
      const variant = group.variants.find(
        (v) => (v.path ?? "").toLowerCase() === (p.path ?? "").toLowerCase(),
      );
      if (variant === undefined) {
        group.variants.push({ path: p.path, pid: p.pid, instances: p.instances });
      } else {
        variant.instances += p.instances;
      }
    }
    const groups = [...map.values()];
    groups.sort((a, b) => {
      return (
        Number(a.system) - Number(b.system) ||
        a.name.toLowerCase().localeCompare(b.name.toLowerCase())
      );
    });
    return groups;
  }, [processes, kw]);

  const filteredInstalled = (installed ?? []).filter(
    (a) => kw === "" || a.name.toLowerCase().includes(kw) || a.location.toLowerCase().includes(kw),
  );
  const blocking = rules.filter((r) => r.enabled).length;
  const paused = rules.length - blocking;

  const fmtTime = (secs: number) => {
    const d = new Date(secs * 1000);
    const p = (n: number) => String(n).padStart(2, "0");
    return `${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
  };

  const appName = (path: string) => path.split(/[\\/]/).pop() ?? path;

  return (
    <div className="page">
      <header className="page-head">
        <button className="icon-btn" onClick={onBack} aria-label="返回">
          ‹
        </button>
        <div className="head-grow">
          <h1 className="logo logo-sm">禁网工具</h1>
          <p className="tagline">按程序禁网 · 热开关 · 随时恢复</p>
        </div>
        <button className="icon-btn" onClick={() => void refresh()} aria-label="刷新">
          ↻
        </button>
      </header>

      {toast !== null && (
        <div className="banner nb-banner-ok">
          <span>{toast}</span>
          <button className="link" onClick={() => setToast(null)}>
            知道了
          </button>
        </div>
      )}
      {error !== null && (
        <div className="banner banner-error">
          <span>{error}</span>
          <button className="link" onClick={() => setError(null)}>
            知道了
          </button>
        </div>
      )}

      {isAndroidClient() ? (
        <div className="empty">
          <p>禁网工具仅支持 Windows 桌面端</p>
          <p className="hint">安卓端没有本机防火墙管理接口</p>
        </div>
      ) : (
        <>
          {/* 未提权时顶部常驻提示：浏览不受限，写规则需要提权 */}
          {status !== null && !elevated && (
            <div className="nb-elev">
              <span className="nb-elev-ico">⚠</span>
              <div className="nb-elev-txt">
                <div className="nb-elev-t">浏览不受限；写入规则需要管理员</div>
                <div className="nb-elev-s">
                  查看进程、已安装程序与禁网清单无需提权。重启后添加 / 暂停 / 移除不再弹窗。
                </div>
              </div>
              <button
                className="nb-elev-btn"
                disabled={busy}
                onClick={() => void runAction(netblockRelaunchElevated, "正在提权重启…")}
              >
                以管理员身份重启
              </button>
            </div>
          )}

          <div className="nb-cols">
            {/* 左：程序来源 */}
            <div className="ops nb-source">
              <div className="ops-head">
                <span className="ops-title">程序来源</span>
                <span className={`ops-chip${elevated ? "" : " warn"}`}>
                  {status === null ? "检测中" : elevated ? "管理员 · 可写入" : "普通权限 · 可浏览"}
                </span>
              </div>

              <div className="nb-tabs">
                <button
                  className={`nb-tab${tab === "processes" ? " on" : ""}`}
                  onClick={() => setTab("processes")}
                >
                  运行中进程
                </button>
                <button
                  className={`nb-tab${tab === "installed" ? " on" : ""}`}
                  onClick={() => setTab("installed")}
                >
                  已安装程序
                </button>
                <button
                  className={`nb-tab${tab === "manual" ? " on" : ""}`}
                  onClick={() => setTab("manual")}
                >
                  手动选择
                </button>
              </div>

              {tab !== "manual" && (
                <div className="nb-search">
                  <span>🔍</span>
                  <input
                    value={keyword}
                    onChange={(e) => setKeyword(e.target.value)}
                    placeholder="键入要搜索的名称或路径…"
                  />
                </div>
              )}

              {tab === "processes" ? (
                <div className="nb-list">
                  {/* 列头：名称 / 状态（任务管理器式） */}
                  <div className="nb-thead">
                    <span>名称</span>
                    <span>状态</span>
                  </div>
                  {processes === null ? (
                    <div className="empty">
                      <div className="spinner" />
                      <p>正在枚举进程…</p>
                    </div>
                  ) : procGroups.length === 0 ? (
                    <div className="empty">
                      <p>没有匹配的进程</p>
                    </div>
                  ) : (
                    procGroups.map((g) => {
                      const key = g.name.toLowerCase();
                      const open = expanded.has(key);
                      // 整组只有一条可禁网路径时，父行直接给禁网按钮
                      const paths = g.variants.filter((v) => v.path !== null);
                      const single = g.variants.length === 1 && paths.length === 1;
                      return (
                        <div key={key}>
                          <div className={`nb-group${g.system ? " sys" : ""}`}>
                            <button
                              className="nb-chev"
                              aria-label={open ? "折叠" : "展开"}
                              onClick={() => toggleGroup(key)}
                            >
                              {open ? "▾" : "▸"}
                            </button>
                            <span className="nb-gico">{g.name.slice(0, 2).toUpperCase()}</span>
                            <div className="nb-info">
                              <div className="nb-name">
                                {g.name}
                                {g.instances > 1 && <span className="nb-count">({g.instances})</span>}
                              </div>
                            </div>
                            {single && paths.length === 1 ? (
                              <button
                                className="nb-blk"
                                disabled={busy}
                                onClick={() =>
                                  setPending({ name: g.name, path: paths[0].path as string })
                                }
                              >
                                禁网
                              </button>
                            ) : (
                              <span className="nb-tag">展开按路径禁网</span>
                            )}
                          </div>
                          {open &&
                            g.variants.map((v, i) => (
                              <div
                                key={`${key}-${i}`}
                                className={`nb-row child${v.path === null ? " sys" : ""}`}
                              >
                                <span className="nb-ico ghost">··</span>
                                <div className="nb-info">
                                  <div className="nb-name dim">
                                    {v.path !== null ? appName(v.path) : "路径不可读（受保护进程）"}
                                    {v.instances > 1 && (
                                      <span className="nb-count">×{v.instances}</span>
                                    )}
                                  </div>
                                  <div className="nb-path">{v.path ?? "PID " + v.pid}</div>
                                </div>
                                {v.path === null ? (
                                  <span className="nb-tag">不可禁网</span>
                                ) : (
                                  <button
                                    className="nb-blk"
                                    disabled={busy}
                                    onClick={() =>
                                      setPending({ name: appName(v.path as string), path: v.path as string })
                                    }
                                  >
                                    禁网
                                  </button>
                                )}
                              </div>
                            ))}
                        </div>
                      );
                    })
                  )}
                </div>
              ) : tab === "installed" ? (
                <div className="nb-list">
                  <div className="nb-thead">
                    <span>名称</span>
                    <span>主程序</span>
                  </div>
                  {installed === null ? (
                    <div className="empty">
                      <div className="spinner" />
                      <p>正在读取已安装程序…</p>
                    </div>
                  ) : filteredInstalled.length === 0 ? (
                    <div className="empty">
                      <p>没有匹配的程序</p>
                    </div>
                  ) : (
                    filteredInstalled.map((a) => (
                      <div key={a.name} className={`nb-row${a.exe === null ? " sys" : ""}`}>
                        <span className="nb-gico">{a.name.slice(0, 2).toUpperCase()}</span>
                        <div className="nb-info">
                          <div className="nb-name">{a.name}</div>
                          <div className="nb-path">{a.exe ?? (a.location || "未定位主程序")}</div>
                        </div>
                        {a.exe === null ? (
                          <span className="nb-tag">未定位主程序</span>
                        ) : (
                          <button
                            className="nb-blk"
                            disabled={busy}
                            onClick={() => setPending({ name: a.name, path: a.exe as string })}
                          >
                            禁网
                          </button>
                        )}
                      </div>
                    ))
                  )}
                </div>
              ) : (
                <div className="nb-drop">
                  <p className="nb-drop-t">选择一个 exe 文件</p>
                  <p className="nb-drop-s">规则只匹配该文件路径，不影响其它程序</p>
                  <button className="nb-drop-btn" disabled={busy} onClick={() => void pickExe()}>
                    选择文件…
                  </button>
                  {manualPath !== null && (
                    <div className="nb-row manual">
                      <span className="nb-gico">EX</span>
                      <div className="nb-info">
                        <div className="nb-name">{appName(manualPath)}</div>
                        <div className="nb-path">{manualPath}</div>
                      </div>
                      <button
                        className="nb-blk"
                        disabled={busy}
                        onClick={() =>
                          setPending({ name: appName(manualPath), path: manualPath })
                        }
                      >
                        禁网
                      </button>
                    </div>
                  )}
                </div>
              )}
            </div>

            {/* 右：已禁网清单 */}
            <div className="ops nb-rules">
              <div className="ops-head">
                <span className="ops-title">已禁网</span>
                <span className="ops-chip">
                  阻断 {blocking} · 暂停 {paused}
                </span>
              </div>

              {rules.length === 0 ? (
                <div className="empty">
                  <p>还没有禁网任何程序</p>
                  <p className="hint">从左侧选择程序，点「禁网」即可</p>
                </div>
              ) : (
                rules.map((r) => (
                  <div key={r.id} className="nb-rule">
                    <div className="nb-rule-head">
                      <span className="nb-gico">{r.name.slice(0, 2).toUpperCase()}</span>
                      <span className="nb-name">{r.name}</span>
                      <span className={`nb-state${r.enabled ? " block" : " paused"}`}>
                        <i />
                        {r.enabled ? "阻断中" : "已暂停"}
                      </span>
                    </div>
                    <div className="nb-path">{r.path}</div>
                    <div className="nb-dirs">
                      <span className={`nb-dir${r.enabled ? " blocked" : ""}`}>
                        IN {r.enabled ? "✕" : "已放行"}
                      </span>
                      <span className={`nb-dir${r.enabled ? " blocked" : ""}`}>
                        OUT {r.enabled ? "✕" : "已放行"}
                      </span>
                    </div>
                    <div className="nb-foot">
                      <button
                        className={`nb-switch${r.enabled ? " on" : ""}`}
                        disabled={busy || !elevated}
                        aria-label={r.enabled ? "暂停禁网" : "恢复禁网"}
                        onClick={() => doToggle(r)}
                      />
                      <span className="nb-sw-label">
                        {r.enabled ? "规则启用中" : "已暂停 · 点击恢复"}
                      </span>
                      <span className="nb-time">{fmtTime(r.addedAt)}</span>
                      <button
                        className="nb-del"
                        disabled={busy || !elevated}
                        aria-label="移除规则"
                        onClick={() => doRemove(r)}
                      >
                        ✕
                      </button>
                    </div>
                    {!r.verified && (
                      <div className="nb-verify-warn">
                        规则在防火墙中未找到（可能已被系统里手动删除），可移除此条目后重新添加
                      </div>
                    )}
                  </div>
                ))
              )}
            </div>
          </div>

          <p className="ops-tip">
            规则名前缀为 <code>qingqian-netblock-</code>，只匹配被禁网 exe 的路径；暂停 = 保留规则但放行，
            移除 = 彻底删除规则。规则持久保存在 Windows 防火墙里，重启后依然生效。
          </p>
        </>
      )}

      {/* 禁网确认层：明确展示将创建的两条规则；无权限时就地提权 */}
      {pending !== null && (
        <div className="nb-mask" onClick={() => setPending(null)}>
          <div className="nb-modal" onClick={(e) => e.stopPropagation()}>
            <div className="nb-modal-t">禁止该程序联网？</div>
            <div className="nb-target">
              <div className="nb-name">{pending.name}</div>
              <div className="nb-path">{pending.path}</div>
            </div>
            <div className="nb-preview">
              <div className="nb-rp">
                <b>✕</b> qingqian-netblock-…-in <span>入站 · BLOCK</span>
              </div>
              <div className="nb-rp">
                <b>✕</b> qingqian-netblock-…-out <span>出站 · BLOCK</span>
              </div>
            </div>
            {elevated ? (
              <>
                <p className="nb-modal-note">
                  规则只匹配这一个 exe 路径，不影响其它任何程序与系统网络；可随时暂停或移除恢复。
                </p>
                <div className="nb-modal-btns">
                  <button
                    className="nb-modal-cancel"
                    disabled={busy}
                    onClick={() => setPending(null)}
                  >
                    取消
                  </button>
                  <button
                    className="nb-modal-go"
                    disabled={busy}
                    onClick={() => doBlock(pending.name, pending.path)}
                  >
                    {busy ? "写入中…" : "立即禁网"}
                  </button>
                </div>
              </>
            ) : (
              <>
                <p className="nb-modal-note">
                  写入防火墙规则需要管理员权限。以管理员身份重启后，本页的添加、暂停、移除都不再弹窗。
                </p>
                <div className="nb-modal-btns">
                  <button
                    className="nb-modal-cancel"
                    disabled={busy}
                    onClick={() => setPending(null)}
                  >
                    取消
                  </button>
                  <button
                    className="nb-modal-go amber"
                    disabled={busy}
                    onClick={() =>
                      void runAction(netblockRelaunchElevated, "正在提权重启…")
                    }
                  >
                    以管理员身份重启
                  </button>
                </div>
              </>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
