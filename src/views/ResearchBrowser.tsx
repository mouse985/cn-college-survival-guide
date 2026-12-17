import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  researchWebAttach,
  researchWebBack,
  researchWebBounds,
  researchWebCaptureOpen,
  researchWebCaptureStatus,
  researchWebCaptureToggle,
  researchWebDetach,
  researchWebForward,
  researchWebHide,
  researchWebNavigate,
  researchWebReload,
} from "../api";

interface Props {
  /** tab 是否激活：激活就挂载并显示，失活隐藏（保留页面，回来即恢复） */
  active: boolean;
}

/** 工作台内嵌浏览器：地址栏由 React 绘制，网页是挂主窗口的原生子 webview */
export default function ResearchBrowser({ active }: Props) {
  const host = useRef<HTMLDivElement>(null);
  const [input, setInput] = useState("");
  const [error, setError] = useState("");
  const [capOn, setCapOn] = useState(false);
  const [capCount, setCapCount] = useState(0);

  // 布局同步：量出容器矩形（CSS px × dpr = 物理像素），挂载时 attach、变化时 bounds
  useEffect(() => {
    const el = host.current;
    if (!el || !active) return;
    const dpr = window.devicePixelRatio || 1;
    const sync = () => {
      const r = el.getBoundingClientRect();
      if (r.width < 40 || r.height < 40) return;
      void researchWebBounds(r.left * dpr, r.top * dpr, r.width * dpr, r.height * dpr).catch(() => {});
    };
    // 首次挂载（attach）在下一帧，等布局稳定
    const id = window.setTimeout(() => {
      const r = el.getBoundingClientRect();
      if (r.width < 40 || r.height < 40) return;
      void researchWebAttach(r.left * dpr, r.top * dpr, r.width * dpr, r.height * dpr).catch(
        (e) => setError(String(e)),
      );
    }, 60);
    const ro = new ResizeObserver(sync);
    ro.observe(el);
    window.addEventListener("scroll", sync, true);
    window.addEventListener("resize", sync);
    return () => {
      window.clearTimeout(id);
      ro.disconnect();
      window.removeEventListener("scroll", sync, true);
      window.removeEventListener("resize", sync);
    };
  }, [active]);

  // 失活隐藏、激活恢复
  useEffect(() => {
    if (active) {
      // active 切回时 attach 自带 show 语义；这里不重复调
    } else {
      void researchWebHide().catch(() => {});
    }
  }, [active]);

  // 组件卸载：彻底移除 webview
  useEffect(() => {
    return () => {
      void researchWebDetach().catch(() => {});
    };
  }, []);

  // 导航完成 → 同步地址栏
  useEffect(() => {
    const un = listen<string>("research-web-url", (e) => {
      setInput(e.payload);
    });
    return () => {
      void un.then((f) => f());
    };
  }, []);

  // 抓包状态轮询（照内置浏览器工具栏的节律，1s 一次；失活即停）
  useEffect(() => {
    if (!active) return;
    let alive = true;
    const tick = () => {
      void researchWebCaptureStatus()
        .then((s) => {
          if (!alive || !s) return;
          setCapOn(s.on);
          setCapCount(s.count);
        })
        .catch(() => {});
    };
    tick();
    const id = window.setInterval(tick, 1000);
    return () => {
      alive = false;
      window.clearInterval(id);
    };
  }, [active]);

  const go = (text: string) => {
    void researchWebNavigate(text)
      .then(() => setError(""))
      .catch((e) => setError(String(e)));
  };

  return (
    <div className="ra-web">
      <div className="ra-web-bar">
        <button type="button" title="后退" onClick={() => void researchWebBack().catch(() => {})}>
          ‹
        </button>
        <button type="button" title="前进" onClick={() => void researchWebForward().catch(() => {})}>
          ›
        </button>
        <button type="button" title="刷新" onClick={() => void researchWebReload().catch(() => {})}>
          ↻
        </button>
        <button
          type="button"
          className={capOn ? "cap-on" : ""}
          title={
            capOn
              ? `抓包中（已记录 ${capCount} 个请求），点击停止`
              : "抓包模式：把请求写成文本日志"
          }
          onClick={() =>
            void researchWebCaptureToggle(!capOn).catch((e) => setError(String(e)))
          }
        >
          ◉
        </button>
        <button
          type="button"
          title="查看抓包日志"
          onClick={() => void researchWebCaptureOpen().catch((e) => setError(String(e)))}
        >
          ▤
        </button>
        <input
          className="ra-web-url"
          value={input}
          placeholder="输入网址或搜索词"
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") go(input.trim());
          }}
        />
        <button type="button" onClick={() => go(input.trim())}>
          前往
        </button>
      </div>
      {error && <div className="ra-f-error">{error}</div>}
      <div className="ra-web-host-wrap">
        <div ref={host} className="ra-web-host" />
        <div className="ra-web-note">网页区域 · 地址栏导航即在此显示（URL 变化自动同步）</div>
      </div>
    </div>
  );
}
