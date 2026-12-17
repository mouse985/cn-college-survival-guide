import { useEffect, useRef, useState } from "react";
import { permissionRequest, permissionSnapshot, type PermissionKind } from "../api";
import { getItem, setItem } from "../qqstore";

/** 这套权限只存在于 Android；桌面端没有「显示在其他应用上层」「自启动」这类概念 */
const IS_ANDROID = navigator.userAgent.includes("Android");

/**
 * 用户已经把「去设置」这件事看过的标记。
 *
 * 只用于 `unknown` 类权限：系统没有查询接口，如果每次启动都弹，
 * 用户会被一个永远消不掉的自启动提示骚扰。首次引导一次，之后以他自己
 * 在手机管家里的设置为准。
 */
const GUIDED_KEY = "qingqian.perms.guided";

/**
 * 引导顺序。
 *
 * 先给「不授权功能当场就不可用」的，再给「会影响后台存活」的：
 * 悬浮窗不开根本没法开始刷课；签名/自启动不开则是刷课开始之后才会慢半拍地出事。
 */
const ORDER: PermissionKind[] = [
  "overlay",
  "notification",
  "battery",
  "autostart",
  "backgroundPopup",
];

interface Copy {
  title: string;
  body: string;
}

const COPY: Record<PermissionKind, Copy> = {
  overlay: {
    title: "允许显示在其他应用上层",
    body: "刷课进度悬浮窗需要这个权限。没有它，退到桌面后看不到进度，也没法用悬浮窗上的按钮停止刷课。",
  },
  notification: {
    title: "允许发送通知",
    body: "前台服务通知和签到提醒都依赖通知权限。关掉通知会让系统更容易把后台服务当成可回收对象。",
  },
  battery: {
    title: "把省电策略设为「无限制」",
    body: "系统默认的省电策略会在后台十来分钟回收进程——悬浮窗和刷课会一起消失。设为无限制后不再受这条策略限制。",
  },
  autostart: {
    title: "允许自启动",
    body: "青签被系统清理后，靠精确闹钟把自己重新拉起来。自启动被拒时系统会直接拒绝重启服务。",
  },
  backgroundPopup: {
    title: "允许后台弹出界面",
    body: "MIUI 对悬浮窗有额外一道开关。不开的话窗口虽然存在，退到后台会被系统隐藏。",
  },
};

/**
 * 启动权限自检。
 *
 * 三个必须遵守的规则：
 *
 * 1. **一次只问一项**。五六个弹窗同时糊上来，用户只会全部点「取消」。
 * 2. **不猜**。系统明确答复 `denied` 才提示；`unknown`（MIUI 自启动 / 后台弹出界面）
 *    只在首次运行引导一次，之后不再骚扰。
 * 3. **不自动重弹**。用户点了「去开启」，回来即使还是没开，也不再弹同一项——
 *    说明他要么没找到、要么不想开。继续弹只会把应用变成流氓软件。
 */
export default function PermissionGate() {
  const [queue, setQueue] = useState<PermissionKind[]>([]);
  const [error, setError] = useState<string | null>(null);
  /** 已经在本次会话里处理过的项：避免从设置页回来又弹一遍 */
  const handled = useRef<Set<PermissionKind>>(new Set());
  const checking = useRef(false);

  useEffect(() => {
    if (!IS_ANDROID) return;
    let alive = true;

    const check = async (initial: boolean) => {
      if (checking.current) return;
      checking.current = true;
      try {
        const snap = await permissionSnapshot();
        if (!alive) return;
        const firstRun = initial && !getItem(GUIDED_KEY);
        const need = ORDER.filter((kind) => {
          if (handled.current.has(kind)) return false;
          const state = snap[kind];
          if (state === "denied") return true;
          // 没有查询接口的项只在首次启动时提醒一次
          return state === "unknown" && firstRun;
        });
        if (need.length === 0) return;
        if (firstRun) setItem(GUIDED_KEY, "1");
        setQueue((prev) => [...prev, ...need.filter((kind) => !prev.includes(kind))]);
      } catch (e) {
        if (alive) setError(String(e));
      } finally {
        checking.current = false;
      }
    };

    void check(true);

    // 用户从系统设置页回来：应用拿不到授权回调，只能在重新可见时再查一次
    const onVisible = () => {
      if (document.visibilityState === "visible") void check(false);
    };
    document.addEventListener("visibilitychange", onVisible);
    window.addEventListener("focus", onVisible);
    return () => {
      alive = false;
      document.removeEventListener("visibilitychange", onVisible);
      window.removeEventListener("focus", onVisible);
    };
  }, []);

  const current = queue[0];
  if (!IS_ANDROID || current === undefined) return null;

  const next = (kind: PermissionKind) => {
    handled.current.add(kind);
    setError(null);
    setQueue((prev) => prev.filter((item) => item !== kind));
  };

  const openSettings = async () => {
    try {
      await permissionRequest(current);
      next(current);
    } catch (e) {
      // 打不开设置页（ROM 上没有这个 Activity）：把真实原因留在弹窗上，
      // 用户照着提示手动去手机管家改，不能静默关掉
      setError(String(e));
    }
  };

  const copy = COPY[current];

  return (
    <div className="modal-mask">
      <div className="modal">
        <div className="modal-head">
          <span className="modal-title">{copy.title}</span>
          <button className="modal-close" aria-label="关闭" onClick={() => next(current)}>
            ×
          </button>
        </div>
        <p className="perm-body">{copy.body}</p>
        {error !== null && <p className="perm-error">{error}</p>}
        <div className="perm-actions">
          <button className="btn-ghost" onClick={() => next(current)}>
            取消
          </button>
          <button className="btn-primary" onClick={() => void openSettings()}>
            {error !== null ? "再试一次" : "去开启"}
          </button>
        </div>
        <p className="perm-count">
          {queue.length > 1 ? `还有 ${queue.length - 1} 项待确认` : "共 1 项待确认"}
        </p>
      </div>
    </div>
  );
}
