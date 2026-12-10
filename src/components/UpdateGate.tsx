import { lazy, Suspense, useEffect, useState } from "react";
import {
  checkUpdateShared,
  installUpdate,
  updateProgress,
  type UpdateInfo,
  type UpdateProgress,
} from "../api";
import { pushBackHandler } from "../backNav";

// 与平台页的更新日志弹窗共用同一份渲染实现，按需加载
const MarkdownBody = lazy(() => import("./MarkdownBody"));

/**
 * 启动版本校验。
 *
 * 挂在整个应用的最外层（main.tsx），与登录态无关：版本过旧时不管有没有登录，
 * 都必须先挡住，否则强制更新可以被「先不登录」绕过。
 *
 * 校验失败（离线、服务端抖动）只记日志、不打扰用户：启动时弹一个网络错误
 * 会让每次没网启动都像坏了；但「服务端明确要求更新」是硬条件，必须弹窗。
 */
export default function UpdateGate() {
  const [info, setInfo] = useState<UpdateInfo | null>(null);
  const [installing, setInstalling] = useState(false);
  const [started, setStarted] = useState(false);
  const [browserMode, setBrowserMode] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [progress, setProgress] = useState<UpdateProgress | null>(null);
  const [watching, setWatching] = useState(false);

  useEffect(() => {
    let alive = true;
    checkUpdateShared()
      .then((result) => {
        if (alive && result.hasUpdate) setInfo(result);
      })
      .catch((e) => console.error("版本校验失败", e));
    return () => {
      alive = false;
    };
  }, []);

  // 强制更新时吞掉返回键：既不能进主界面，也不能退出应用
  const forced = info?.isForceUpdate === true;
  useEffect(() => {
    if (info === null) return;
    return pushBackHandler(() => {
      if (!forced) setInfo(null);
    });
  }, [info, forced]);

  // 下载进度：直接读系统 DownloadManager 的字节数，500ms 一次。
  // 停止条件只有三个：failed（失败可重试）、idle（没有活动下载）、ready（安装器已调起）。
  // installing（复制校验中）和 successful 都要继续轮询等结果——
  // 这是「下载成功但更新失败」的修复点之一：失败的原因现在会从这里带回界面。
  useEffect(() => {
    if (!watching) return;
    let alive = true;
    let timer = 0;
    const tick = async () => {
      try {
        const next = await updateProgress();
        if (!alive) return;
        setProgress(next);
        if (
          next.status === "failed" ||
          next.status === "idle" ||
          next.status === "ready"
        ) {
          setWatching(false);
          if (next.status === "failed") {
            setError(next.error !== "" ? next.error : "下载失败，请重试");
          }
          return;
        }
      } catch {
        // 单次查询失败不结束轮询，下一轮继续
      }
      timer = window.setTimeout(() => void tick(), 500);
    };
    void tick();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [watching]);

  if (info === null) return null;

  const startInstall = async () => {
    setInstalling(true);
    setError(null);
    setProgress(null);
    try {
      const outcome = await installUpdate(info.downloadUrl, info.latestVersion);
      setStarted(true);
      // 浏览器通道没有应用内进度可轮询：打开下载页即完成本端职责
      if (outcome.mode === "browser") {
        setBrowserMode(true);
        setWatching(false);
      } else {
        setBrowserMode(false);
        setWatching(true);
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setInstalling(false);
    }
  };

  const close = forced ? undefined : () => setInfo(null);

  return (
    <div className="modal-mask">
      <div className="modal">
        <div className="modal-head">
          <span className="modal-title">
            {forced ? "需要更新后才能继续使用" : "发现新版本"}
          </span>
          {close && (
            <button className="modal-close" onClick={close} aria-label="关闭">
              ×
            </button>
          )}
        </div>

        <p className="perm-body">
          当前版本 {info.currentVersion} → 最新版本 {info.latestVersion}
        </p>

        {info.changelog !== "" && (
          <Suspense fallback={<p className="perm-body">{info.changelog}</p>}>
            <MarkdownBody text={info.changelog} />
          </Suspense>
        )}

        {info.publishTime !== "" && (
          <p className="update-meta">发布时间 {info.publishTime}</p>
        )}

        {started && progress !== null && progress.status !== "idle" && (
          <>
            {progress.total > 0 && (
              <div className="update-progress">
                <span
                  style={{
                    width: `${Math.max(0, Math.min(100, progress.percent))}%`,
                  }}
                />
              </div>
            )}
            <p className="update-meta">
              {progress.status === "ready"
                ? "已调起系统安装界面，请在弹出的安装器中完成更新"
                : progress.status === "installing"
                  ? "下载完成，正在准备安装包…"
                  : progress.status === "successful"
                    ? "下载完成，正在打开系统安装界面…"
                    : progress.total > 0
                      ? `${formatBytes(progress.downloaded)} / ${formatBytes(progress.total)} · ${progress.percent}%`
                      : "正在连接下载…"}
            </p>
          </>
        )}

        {started && browserMode && progress === null && (
          <p className="update-meta">已在新窗口打开下载页，下载安装完成后重新打开应用即可</p>
        )}

        {started && !browserMode && progress === null && (
          <p className="update-meta">正在启动下载…</p>
        )}

        {error !== null && <p className="perm-error">{error}</p>}

        <div className="perm-actions">
          {close && (
            <button className="btn-ghost" onClick={close}>
              稍后再说
            </button>
          )}
          <button
            className="btn-primary"
            disabled={installing || watching}
            onClick={() => void startInstall()}
          >
            {installing
              ? "正在启动…"
              : watching
                ? "下载中…"
                : started
                  ? "重新下载"
                  : "立即更新"}
          </button>
        </div>
      </div>
    </div>
  );
}

/** 字节数 → 人类可读大小 */
function formatBytes(value: number): string {
  if (value <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB"];
  let size = value;
  let unit = 0;
  while (size >= 1024 && unit < units.length - 1) {
    size /= 1024;
    unit += 1;
  }
  return `${size.toFixed(unit === 0 ? 0 : 1)} ${units[unit]}`;
}
