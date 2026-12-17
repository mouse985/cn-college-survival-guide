import { useCallback, useEffect, useState } from "react";
import {
  adguardClearStats,
  adguardRequest,
  adguardSetEnabled,
  adguardSnapshot,
  isAndroidClient,
} from "../api";
import { confirmDialog } from "../dialog";
import type { AdGuardSnapshot } from "../types";

interface Props {
  onBack: () => void;
}

/**
 * 防广告设置页（安卓专属）。
 *
 * 页面只做三件事：开关青签自己的守卫、引导用户在系统里绑定无障碍服务、
 * 展示本机统计。识别逻辑全在 `:guard` 进程的 `AdGuardService` 里，
 * 这里读不到任何屏幕内容。
 */
export default function AdGuard({ onBack }: Props) {
  const [snap, setSnap] = useState<AdGuardSnapshot | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const next = await adguardSnapshot();
      setSnap(next);
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  }, []);

  useEffect(() => {
    if (!isAndroidClient()) return;
    void refresh();
  }, [refresh]);

  // 用户从系统无障碍页返回时重新查询：刚在系统里打开/关闭了服务，状态必须立刻反映
  useEffect(() => {
    if (!isAndroidClient()) return;
    const onVisible = () => {
      if (document.visibilityState === "visible") void refresh();
    };
    document.addEventListener("visibilitychange", onVisible);
    window.addEventListener("focus", onVisible);
    return () => {
      document.removeEventListener("visibilitychange", onVisible);
      window.removeEventListener("focus", onVisible);
    };
  }, [refresh]);

  const toggle = async () => {
    if (snap === null) return;
    setBusy(true);
    setError(null);
    const next = !snap.enabled;
    try {
      await adguardSetEnabled(next);
      setToast(
        next
          ? "已开启：请按下方两步在系统里授权无障碍服务"
          : "已关闭：不再处理任何窗口",
      );
      await refresh();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const openSettings = async (kind: "accessibility" | "appDetails") => {
    try {
      await adguardRequest(kind);
    } catch (e) {
      setError(String(e));
    }
  };

  const clearStats = async () => {
    const ok = await confirmDialog({
      title: "清空统计",
      message: "清空本机防广告统计？只清命中次数，不影响开关与规则。",
      confirmText: "清空",
      danger: true,
    });
    if (!ok) return;
    setBusy(true);
    setError(null);
    try {
      await adguardClearStats();
      await refresh();
      setToast("统计已清空");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const fmtLast = (ms: number) =>
    ms > 0 ? new Date(ms).toLocaleString() : "还没有动作";

  const packages =
    snap === null
      ? []
      : Object.entries(snap.stats.byPackage)
          .sort((a, b) => b[1].clicked - a[1].clicked)
          .slice(0, 10);

  return (
    <div className="page">
      <header className="page-head">
        <button className="icon-btn" onClick={onBack} aria-label="返回">
          ‹
        </button>
        <div className="head-grow">
          <h1 className="logo logo-sm">防广告</h1>
          <p className="tagline">开屏自动跳过 · 摇一摇抢时间窗</p>
        </div>
        <button className="icon-btn" onClick={() => void refresh()} aria-label="刷新">
          ↻
        </button>
      </header>

      {toast !== null && (
        <div className="banner banner-ok">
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

      {!isAndroidClient() ? (
        <div className="empty">
          <p>防广告守卫仅支持安卓端</p>
          <p className="hint">桌面端没有系统级无障碍服务</p>
        </div>
      ) : snap === null ? (
        <div className="empty">
          <div className="spinner" />
          <p>正在读取状态…</p>
        </div>
      ) : (
        <>
          <section className="ops">
            <div className="ops-head">
              <span className="ops-title">守卫状态</span>
              <span
                className={`ops-chip${
                  snap.enabled && snap.serviceEnabled ? "" : " warn"
                }`}
              >
                {snap.enabled
                  ? snap.serviceEnabled
                    ? "运行中"
                    : "等待系统授权"
                  : "已关闭"}
              </span>
            </div>
            <div className="ops-row">
              <div className="ops-main">
                <div className="ops-name">自动跳过开屏广告</div>
                <div className="ops-sub">
                  识别广告页后点「跳过」；摇一摇广告先关掉广告页
                </div>
              </div>
              <div className="ops-actions">
                <button
                  className={`switch${snap.enabled ? " on" : ""}`}
                  disabled={busy}
                  onClick={() => void toggle()}
                  aria-label="防广告总开关"
                >
                  <span className="knob" />
                </button>
              </div>
            </div>
            <div className="ops-row">
              <div className="ops-main">
                <div className="ops-name">系统无障碍服务</div>
                <div className="ops-sub">
                  {snap.serviceEnabled
                    ? "已绑定；重启手机后由系统自动恢复"
                    : "尚未绑定：按下方两步开启"}
                </div>
              </div>
              <div className="ops-actions">
                <button
                  className="btn-mini"
                  onClick={() => void openSettings("accessibility")}
                >
                  打开设置
                </button>
              </div>
            </div>
          </section>

          {(!snap.serviceEnabled || !snap.enabled) && (
            <section className="ops">
              <div className="ops-head">
                <span className="ops-title">两步开启</span>
              </div>
              <div className="ag-step">
                <span className="ag-step-no">1</span>
                <div className="ag-step-body">
                  <div className="ops-name">打开系统无障碍设置</div>
                  <div className="ops-sub">
                    设置 → 无障碍 → 已下载的服务
                  </div>
                </div>
                <button
                  className="btn-mini"
                  onClick={() => void openSettings("accessibility")}
                >
                  打开
                </button>
              </div>
              <div className="ag-step">
                <span className="ag-step-no">2</span>
                <div className="ag-step-body">
                  <div className="ops-name">找到「青签防广告」并开启</div>
                  <div className="ops-sub">
                    开关是灰色时：先到「应用详情」→ 右上角 ⋮ → 允许受限设置，再回来开启
                  </div>
                </div>
                <button
                  className="btn-mini"
                  onClick={() => void openSettings("appDetails")}
                >
                  应用详情
                </button>
              </div>
            </section>
          )}

          <section className="ops">
            <div className="ops-head">
              <span className="ops-title">本机统计</span>
              <button
                className="link"
                disabled={busy}
                onClick={() => void clearStats()}
              >
                清空
              </button>
            </div>
            <div className="ops-row">
              <div className="ops-main">
                <div className="ops-name">已跳过 / 失败</div>
                <div className="ops-sub">最近动作：{fmtLast(snap.stats.lastAt)}</div>
              </div>
              <div className="ops-actions ag-nums">
                {snap.stats.clicked} / {snap.stats.failed}
              </div>
            </div>
            <div className="ops-row">
              <div className="ops-main">
                <div className="ops-name">节点树为空</div>
                <div className="ops-sub">
                  Flutter / 游戏引擎渲染的广告读不到控件，不做猜测
                </div>
              </div>
              <div className="ops-actions ag-nums">{snap.stats.emptyTree}</div>
            </div>
            {packages.length > 0 && (
              <div className="ops-row">
                <div className="ops-main">
                  <div className="ops-name">命中的应用</div>
                  <div className="ops-sub">
                    {packages
                      .map(([pkg, item]) => `${pkg} · ${item.clicked} 次`)
                      .join("　")}
                  </div>
                </div>
              </div>
            )}
          </section>

          <p className="hint ag-foot">
            规则版本 {snap.rulesVersion} · 识别全部在本机完成，不截屏、不上传、不记录屏幕文字
          </p>
        </>
      )}
    </div>
  );
}
