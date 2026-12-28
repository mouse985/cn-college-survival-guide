import { isAndroidClient } from "../api";
import { useCallback, useEffect, useState } from "react";
import {
  systemLocationElevateProbe,
  systemLocationProbe,
} from "./systemLocationApi";
import type { SystemLocationReport } from "./systemLocationApi";

interface Props {
  onBack: () => void;
}

/**
 * 系统级定位能力页。
 *
 * 这里只做探测与提权通道，不修改系统定位：
 * 官方 GeolocationProvider 属于微软 LAF，缺包身份/runFullTrust/token
 * 时如实展示缺口，避免让用户以为开关已经生效。
 */
export default function SystemLocation({ onBack }: Props) {
  const [report, setReport] = useState<SystemLocationReport | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      setReport(await systemLocationProbe());
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }, []);

  useEffect(() => {
    let alive = true;
    setBusy(true);
    systemLocationProbe()
      .then((r) => {
        if (alive) setReport(r);
      })
      .catch((e) => {
        if (alive) setError(String(e));
      })
      .finally(() => {
        if (alive) setBusy(false);
      });
    return () => {
      alive = false;
    };
  }, []);

  const elevate = async () => {
    setBusy(true);
    setError(null);
    try {
      setReport(await systemLocationElevateProbe());
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const unlocked = report?.lafUnlocked === true;

  return (
    <div className="page">
      <header className="page-head">
        <button className="icon-btn" onClick={onBack} aria-label="返回">
          ‹
        </button>
        <div className="head-grow">
          <h1 className="logo logo-sm">系统定位</h1>
          <p className="tagline">官方 LAF 覆盖 · 能力探测</p>
        </div>
        <button className="icon-btn" onClick={() => void refresh()} aria-label="重新检测">
          ↻
        </button>
      </header>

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
          <p>系统级定位仅支持 Windows 桌面端</p>
          <p className="hint">Android 继续使用系统 GPS 注入，不经过 LAF</p>
        </div>
      ) : (
        <>
          <div className="ops">
            <div className="ops-head">
              <span className="ops-title">当前状态</span>
              <span className={`ops-chip${unlocked ? "" : " warn"}`}>
                {report === null ? "检测中" : unlocked ? "系统级可用" : "未解锁"}
              </span>
            </div>

            {report === null ? (
              <div className="empty">
                <div className="spinner" />
                <p>正在检测系统能力…</p>
              </div>
            ) : (
              <>
                <div className="ops-row">
                  <div className="ops-main">
                    <div className="ops-name">Windows</div>
                    <div className="ops-sub">
                      {report.windowsVersion || report.platform} · build {report.build}
                    </div>
                  </div>
                </div>

                <div className="ops-row">
                  <div className="ops-main">
                    <div className="ops-name">管理员权限</div>
                    <div className="ops-sub">
                      {report.elevated
                        ? "已提权"
                        : "普通权限（LAF 不依赖管理员；提权只用于安装类操作）"}
                    </div>
                  </div>
                </div>

                <div className="ops-row">
                  <div className="ops-main">
                    <div className="ops-name">MSIX 包身份</div>
                    <div className="ops-sub">
                      {report.packaged
                        ? report.packageName || "已打包"
                        : "未打包：系统级覆盖要求 MSIX/稀疏包"}
                    </div>
                  </div>
                </div>

                <div className="ops-row">
                  <div className="ops-main">
                    <div className="ops-name">runFullTrust</div>
                    <div className="ops-sub">
                      {report.runFullTrust
                        ? "清单已声明"
                        : "未检测到：需要在 AppxManifest.xml 声明"}
                    </div>
                  </div>
                </div>

                <div className="ops-row">
                  <div className="ops-main">
                    <div className="ops-name">LAF API</div>
                    <div className="ops-sub">
                      {report.lafSupported
                        ? "GeolocationProvider 可激活"
                        : "系统不支持（需要 Windows 11 24H2+）"}
                    </div>
                  </div>
                </div>

                <div className="ops-row">
                  <div className="ops-main">
                    <div className="ops-name">LAF 解锁</div>
                    <div className="ops-sub">
                      {report.lafUnlocked
                        ? "已解锁"
                        : `未解锁：${report.lafFeature}`}
                    </div>
                  </div>
                </div>

                {report.lafError !== null && (
                  <div className="ops-row">
                    <div className="ops-main">
                      <div className="ops-name">原始错误</div>
                      <div className="ops-sub">{report.lafError}</div>
                    </div>
                  </div>
                )}

                {report.packageNote !== null && (
                  <div className="ops-row">
                    <div className="ops-main">
                      <div className="ops-name">包身份备注</div>
                      <div className="ops-sub">{report.packageNote}</div>
                    </div>
                  </div>
                )}
              </>
            )}
          </div>

          <div className="ops">
            <div className="ops-head">
              <span className="ops-title">下一步</span>
            </div>
            <p className="ops-tip ops-tip-top">
              {report === null ? "正在检测…" : report.recommended}
            </p>
          </div>

          <div style={{ display: "grid", gap: 10 }}>
            <button className="btn-block" onClick={() => void refresh()} disabled={busy}>
              {busy ? "检测中…" : "重新检测"}
            </button>
            <button className="btn-block" onClick={() => void elevate()} disabled={busy}>
              以管理员身份重新探测
            </button>
          </div>

          <p className="ops-tip">
            此页不会修改系统定位。真正的问题在于：Windows 没有管理员就能用的系统级位置注入接口，
            官方路线必须拿到微软的 LAF 解锁 token，并让青签以 MSIX/稀疏包身份运行。
            青签内置浏览器的模拟定位不受影响，可继续使用。
          </p>
        </>
      )}
    </div>
  );
}
