import { useCallback, useEffect, useRef, useState } from "react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { terminalClose, terminalOpen, terminalRead, terminalResize, terminalWrite } from "../api";

interface Props {
  onBack: () => void;
}

const POLL_MS = 40;

/**
 * 终端（仅桌面端）
 *
 * 每次进入页面开一个持久 PTY 会话（codex 执行栈）：键入走 terminal_write，
 * 输出增量靠 terminal_read 轮询拉回；进程退出后可重开。cwd 可切换，
 * 会话随切换重开。安卓没有终端地基，入口卡片本就不出现。
 *
 * [qingqian] PTY 行列必须与 xterm 实际布局一致：PSReadLine 按 PTY 宽度排版
 * 重绘，尺寸不一致会让横幅折行数对不上，行号整体错位（重绘跳行、退格删不掉）。
 * 所以先 fit 拿行列再开会话，窗口变化后调 terminal_resize 同步。
 */
export default function TerminalPage({ onBack }: Props) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const termRef = useRef<Terminal | null>(null);
  const fitRef = useRef<FitAddon | null>(null);
  // 会话 id 放 ref：轮询循环与键入回调都要读最新值，state 会拖一帧
  const sessionRef = useRef<number | null>(null);
  // React StrictMode dev 双挂载会让 openSession 并发跑两次：一次 open 在途时
  // 直接忽略后到的调用，避免开出两个会话互相覆盖
  const openInFlight = useRef(false);
  const aliveRef = useRef(true);
  const [cwd, setCwd] = useState("");
  const [cwdInput, setCwdInput] = useState("");
  const [status, setStatus] = useState<"opening" | "ready" | "exited" | "error">("opening");
  const [error, setError] = useState<string | null>(null);

  /** fit 出当前行列；容器还没布局时给兜底值 */
  const fittedSize = useCallback((): { rows: number; cols: number } => {
    const fit = fitRef.current;
    if (!fit || !hostRef.current) return { rows: 24, cols: 80 };
    try {
      fit.fit();
    } catch {
      // 布局未完成，沿用兜底
    }
    const term = termRef.current;
    return {
      rows: term?.rows ?? 24,
      cols: term?.cols ?? 80,
    };
  }, []);

  /** 开会话 + 启动轮询；cwd 变化或进程退出后重开会调这里 */
  const openSession = useCallback(
    async (dir: string) => {
      const term = termRef.current;
      if (!term || openInFlight.current) return;
      openInFlight.current = true;
      setStatus("opening");
      setError(null);
      const { rows, cols } = fittedSize();
      try {
        const receipt = await terminalOpen(dir, rows, cols);
        if (!aliveRef.current || receipt === null) {
          if (receipt !== null) void terminalClose(receipt.session_id).catch(() => {});
          return;
        }
        sessionRef.current = receipt.session_id;
        // 初始输出（提示符）先上屏：ConPTY 差分渲染默认对端已含此前内容，
        // 丢初始帧会让后续增量全部错位（漂浮乱字的根源）
        if (receipt.output) term.write(receipt.output);
        setStatus("ready");
        pollLoop(receipt.session_id);
      } catch (e) {
        setStatus("error");
        setError(String(e));
      } finally {
        openInFlight.current = false;
      }
      // eslint-disable-next-line react-hooks/exhaustive-deps
    },
    [fittedSize],
  );

  /** 输出增量轮询：拉到就写进 xterm；进程退出后标记状态 */
  const pollLoop = useCallback((sessionId: number) => {
    const tick = async () => {
      if (!aliveRef.current || sessionRef.current !== sessionId) return;
      try {
        const receipt = await terminalRead(sessionId);
        if (!receipt) return;
        if (receipt.output) termRef.current?.write(receipt.output);
        if (receipt.exited) {
          setStatus("exited");
          sessionRef.current = null;
          return;
        }
      } catch {
        // 会话被后端关掉（页面关闭等）：安静退出轮询
        sessionRef.current = null;
        return;
      }
      window.setTimeout(tick, POLL_MS);
    };
    // 首轮立即拉一次：open 回执与轮询启动之间的空档里到达的输出（提示符
    // 常在最后一刻才打印）不能等 40ms，否则会表现为"少一行提示符"
    void tick();
  }, []);

  // 挂载：建 xterm 实例 → 布局稳定后按实际行列开会话；卸载：关会话
  useEffect(() => {
    aliveRef.current = true;
    const term = new Terminal({
      fontFamily: "Consolas, 'Cascadia Mono', monospace",
      fontSize: 13,
      convertEol: false,
      cursorBlink: true,
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(hostRef.current!);
    termRef.current = term;
    fitRef.current = fit;
    term.focus();

    // 初始 cwd：用户主目录（后端兜底），键入 cd 由 shell 自己处理。
    // 必须等首帧布局完成（fit 出真实行列）再开会话
    const startup = window.setTimeout(() => {
      void openSession("");
    }, 60);

    // 用户键入直接喂后端（纯写入）；回显由 PTY 原样回来、统一走 read 轮询上屏。
    // 串行化写入：快速击键时保证字节顺序，不让两次 invoke 并发抢 PTY
    let writeChain: Promise<void> = window.Promise.resolve();
    const dataDisposable = term.onData((data) => {
      const sessionId = sessionRef.current;
      if (!sessionId) return;
      writeChain = writeChain.then(() =>
        terminalWrite(sessionId, data).catch(() => {}),
      );
    });

    /** 布局变化：fit 后把新行列同步给 PTY（PSReadLine 会按新宽度重新排版） */
    const syncSize = () => {
      const sessionId = sessionRef.current;
      if (!sessionId) return;
      const { rows, cols } = fittedSize();
      void terminalResize(sessionId, rows, cols).catch(() => {});
    };
    window.addEventListener("resize", syncSize);

    return () => {
      aliveRef.current = false;
      window.removeEventListener("resize", syncSize);
      window.clearTimeout(startup);
      dataDisposable.dispose();
      const sessionId = sessionRef.current;
      sessionRef.current = null;
      if (sessionId) void terminalClose(sessionId).catch(() => {});
      term.dispose();
    };
  }, [openSession, fittedSize]);

  /** 切换工作目录：关旧会话，开新会话 */
  const switchCwd = async () => {
    const dir = cwdInput.trim();
    if (!dir || dir === cwd) return;
    const old = sessionRef.current;
    sessionRef.current = null;
    if (old) await terminalClose(old).catch(() => {});
    termRef.current?.reset();
    setCwd(dir);
    void openSession(dir);
  };

  /** 进程退出后重开 */
  const reopen = () => {
    termRef.current?.reset();
    void openSession(cwd);
  };

  return (
    <div className="page qx-terminal">
      <header className="qx-phd">
        <button className="qx-back" type="button" onClick={onBack}>
          返回
        </button>
        <div className="qx-phd-main">
          <h1 className="qx-brand">终端</h1>
          <p className="qx-brand-sub">
            {status === "ready" && "沙箱会话已连接 · 命令只能写工作目录与临时目录"}
            {status === "opening" && "正在打开会话…"}
            {status === "exited" && "进程已退出"}
            {status === "error" && "会话打开失败"}
          </p>
        </div>
        {status === "exited" && (
          <button className="qx-tray" type="button" onClick={reopen}>
            重新打开
          </button>
        )}
      </header>

      <div className="qx-terminal-bar">
        <input
          className="qx-input"
          type="text"
          placeholder="工作目录（如 D:\porject\qingqian），回车切换"
          value={cwdInput}
          onChange={(e) => setCwdInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") void switchCwd();
          }}
        />
        {cwd && <span className="qx-terminal-cwd">{cwd}</span>}
      </div>

      {error && <div className="qx-terminal-error">{error}</div>}

      <div ref={hostRef} className="qx-terminal-host" />
    </div>
  );
}
