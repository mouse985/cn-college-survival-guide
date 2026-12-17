import { useCallback, useEffect, useRef, useState } from "react";
import { emit, listen } from "@tauri-apps/api/event";
import type {
  AnswerFlow,
  AudioDeviceInfo,
  AudioSource,
  ContextEntry,
  IaConfigView,
  IaStatus,
  IaStreamStatus,
} from "../types";
import {
  iaAnswers,
  iaConfigView,
  iaContextClear,
  iaContextNote,
  iaContextRemove,
  iaContextView,
  iaDevices,
  iaStart,
  iaStatus,
  iaStop,
  interviewStart,
  interviewSetCaptureGuard,
  interviewStatus,
  interviewStop,
} from "../api";
import { confirmDialog } from "../dialog";
import {
  DEFAULT_OVERLAY_STYLE,
  loadOverlayStyle,
  overlayCssVars,
  OVERLAY_STYLE_EVENT,
  saveOverlayStyle,
  type OverlayStyle,
} from "../overlayStyle";

interface Props {
  onBack: () => void;
  /** 跳到「智能体 → 面试助手」：两个智能体的模型配置在那里 */
  onOpenAgentConfig: () => void;
}

const COORD_LABEL: Record<string, string> = {
  listening: "聆听中",
  analyzing: "分析中",
  idle: "空闲",
};

const ANSWERER_LABEL: Record<string, string> = {
  answering: "作答中",
  idle: "空闲",
};

/** 上下文的角色 → 时间线头像单字 */
const ROLE_CHAR: Record<string, string> = {
  interviewer: "官",
  candidate: "我",
  note: "记",
};

/** 玉印状态章的字：待 / 聆 / 析 / 答 */
const SEAL_CHAR: Record<string, string> = {
  idle: "待",
  listening: "聆",
  analyzing: "析",
  answering: "答",
};

const GAUGE_CIRC = 257.6; // r=41 的周长
const HIST_MAX = 120; // 波形历史点数：250ms 一次 = 30 秒

function streamOf(status: IaStatus | null, source: AudioSource): IaStreamStatus | null {
  return status?.streams.find((s) => s.source === source) ?? null;
}

function mmss(total: number): string {
  const m = Math.floor(total / 60);
  const s = total % 60;
  return `${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
}

/** "HH:MM:SS" → 秒（当日 0 点起算），解析不动返回 -1 */
function sodOf(at: string): number {
  const parts = at.split(":").map((n) => Number(n));
  if (parts.length !== 3 || parts.some((n) => !Number.isFinite(n))) return -1;
  return parts[0] * 3600 + parts[1] * 60 + parts[2];
}

/**
 * 面试助手控制台（仅 Windows 桌面端）——「玉雕控制台」设计。
 *
 * 1. 玉印总控条：旋转玉环状态章（待/聆/析/答）+ 计时 + 回声消除 + 主开关；
 * 2. 输入源：考官环形电平仪表、考生竖条仪表、双通道滚动波形图；
 * 3. 回答流 / 主上下文双 Tab：回答流含流式草稿态，上下文为角色时间线；
 * 4. 段落时间轴：把主控本轮切过的段（判题/闲聊）铺在时间轴上。
 *
 * 数据流与旧版完全一致：三路轮询（250ms/1s/1.5s）+ 草稿事件直听；
 * 模型配置在「智能体 → 面试助手」页。
 */
export default function InterviewAssistant({ onBack, onOpenAgentConfig }: Props) {
  const [status, setStatus] = useState<IaStatus | null>(null);
  const [answers, setAnswers] = useState<AnswerFlow[]>([]);
  const [context, setContext] = useState<ContextEntry[]>([]);
  const [config, setConfig] = useState<IaConfigView | null>(null);

  const [outputDevices, setOutputDevices] = useState<AudioDeviceInfo[]>([]);
  const [inputDevices, setInputDevices] = useState<AudioDeviceInfo[]>([]);
  const [outputDevice, setOutputDevice] = useState("");
  const [inputDevice, setInputDevice] = useState("");
  const [aec, setAec] = useState(true);

  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState("");
  const [error, setError] = useState<string | null>(null);
  /** 悬浮窗外观：调一下立刻落盘并广播，运行中的悬浮窗即时重画 */
  const [overlayStyle, setOverlayStyle] = useState<OverlayStyle>(() => loadOverlayStyle());
  const [styleOpen, setStyleOpen] = useState(false);
  /**
   * 防录屏开关偏好。后端每次进程启动都重置为开（用户明确要求不落盘），
   * 这里初值跟着后端默认走，挂载后再用 interview_status 校正一次。
   */
  const [captureGuard, setCaptureGuard] = useState(true);
  /** 流式作答草稿（与悬浮窗同源的事件） */
  const [draft, setDraft] = useState<{ question: string; text: string } | null>(null);
  /** 平均响应秒数：草稿出现 → 完整答案落定 */
  const [avgLatency, setAvgLatency] = useState<number | null>(null);

  const pageAlive = useRef(true);
  const qaRef = useRef<HTMLDivElement | null>(null);
  /** 回答流是否贴着底部：流式每 60ms 更新一次，用户上翻看历史时不要强行拽回 */
  const stickBottom = useRef(true);
  const loCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const micCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const histLo = useRef<number[]>([]);
  const histMic = useRef<number[]>([]);
  /** 本轮会话开始的本地毫秒时间：段落时间轴的零点 */
  const sessionStart = useRef<number | null>(null);
  /** 草稿出现时刻，按问题摘要记：用于平均响应统计 */
  const draftT0 = useRef<Map<string, number>>(new Map());
  const latencies = useRef<number[]>([]);

  /* ---------- 波形绘制 ---------- */

  const drawWave = useCallback((canvas: HTMLCanvasElement | null, hist: number[]) => {
    if (canvas === null) return;
    const ctx = canvas.getContext("2d");
    if (ctx === null) return;
    const w = canvas.width;
    const h = canvas.height;
    ctx.clearRect(0, 0, w, h);
    // 电平 0-1000 → 0-1 的相对高度
    const yOf = (v: number) => h - 3 - Math.min(1, v / 1000) * (h - 6);
    ctx.beginPath();
    const data = hist.length === 0 ? [0] : hist;
    data.forEach((v, i) => {
      const x = (i / (data.length - 1)) * w;
      const y = yOf(v);
      if (i === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    });
    const grad = ctx.createLinearGradient(0, 0, w, 0);
    grad.addColorStop(0, "rgba(34, 160, 110, 0.5)");
    grad.addColorStop(1, "#6fddb4");
    ctx.strokeStyle = grad;
    ctx.lineWidth = 1.6;
    ctx.stroke();
    ctx.lineTo(w, h);
    ctx.lineTo(0, h);
    ctx.closePath();
    ctx.fillStyle = "rgba(61, 220, 151, 0.08)";
    ctx.fill();
  }, []);

  /* ---------- 轮询 ---------- */

  const refreshStatus = useCallback(async () => {
    try {
      const next = await iaStatus();
      if (!pageAlive.current) return;
      setStatus(next);
      // 波形历史：运行中持续累积，停下归零
      if (next.running) {
        histLo.current.push(streamOf(next, "loopback")?.level ?? 0);
        histMic.current.push(streamOf(next, "microphone")?.level ?? 0);
        if (histLo.current.length > HIST_MAX) histLo.current.shift();
        if (histMic.current.length > HIST_MAX) histMic.current.shift();
        // 页面中途打开或刷新：用已运行时长反推会话零点
        if (sessionStart.current === null) {
          sessionStart.current = Date.now() - next.seconds * 1000;
        }
      } else {
        histLo.current = [];
        histMic.current = [];
      }
      drawWave(loCanvasRef.current, histLo.current);
      drawWave(micCanvasRef.current, histMic.current);
    } catch {
      // 轮询失败不弹窗：避免离开页面后仍在报警
    }
  }, [drawWave]);

  const refreshAnswers = useCallback(async () => {
    try {
      const next = await iaAnswers();
      if (!pageAlive.current) return;
      setAnswers(next);
      // 草稿同题的完整答案已落定：收草稿 + 记响应耗时
      setDraft((cur) => {
        if (cur === null) return null;
        const last = next[next.length - 1];
        return last !== undefined && last.question === cur.question ? null : cur;
      });
      const last = next[next.length - 1];
      if (last !== undefined && draftT0.current.has(last.question)) {
        const t0 = draftT0.current.get(last.question);
        draftT0.current.delete(last.question);
        if (t0 !== undefined) {
          latencies.current.push((Date.now() - t0) / 1000);
          const avg =
            latencies.current.reduce((a, b) => a + b, 0) / latencies.current.length;
          setAvgLatency(Math.round(avg * 10) / 10);
        }
      }
    } catch {
      // 回答流是辅助信息，读取失败不影响采集
    }
  }, []);

  const refreshContext = useCallback(async () => {
    try {
      const next = await iaContextView();
      if (pageAlive.current) setContext(next);
    } catch {
      // 上下文是辅助信息，读取失败不影响采集
    }
  }, []);

  useEffect(() => {
    pageAlive.current = true;
    void refreshStatus();
    void refreshAnswers();
    void refreshContext();
    void iaConfigView()
      .then((view) => {
        if (pageAlive.current) setConfig(view);
      })
      .catch((e) => setError(String(e)));
    // 防录屏偏好由后端持有（进程重启恢复为开），进页面时对一次
    void interviewStatus()
      .then((s) => {
        if (pageAlive.current) setCaptureGuard(s.captureGuardPref);
      })
      .catch(() => {});
    void iaDevices("output")
      .then((list) => {
        if (!pageAlive.current) return;
        setOutputDevices(list);
        const def = list.find((d) => d.isDefault);
        if (def) setOutputDevice(def.name);
      })
      .catch((e) => setError(String(e)));
    void iaDevices("input")
      .then((list) => {
        if (!pageAlive.current) return;
        setInputDevices(list);
        const def = list.find((d) => d.isDefault);
        if (def) setInputDevice(def.name);
      })
      .catch((e) => setError(String(e)));
    // 草稿事件直听：比轮询 answers 更快把「作答中」亮出来
    const unPartial = listen<{ question: string; text: string }>(
      "interview://answer-partial",
      (event) => {
        if (!pageAlive.current) return;
        setDraft(event.payload);
        const q = event.payload.question;
        if (!draftT0.current.has(q)) draftT0.current.set(q, Date.now());
      },
    );
    return () => {
      pageAlive.current = false;
      void unPartial.then((off) => off());
    };
  }, [refreshStatus, refreshAnswers, refreshContext]);

  const running = status?.running ?? false;

  // 会话节奏：运行中 250ms/1s/1.5s 三路轮询；停下来降到 2s/5s，上下文不再轮询
  useEffect(() => {
    const statusTimer = window.setInterval(() => {
      void refreshStatus();
    }, running ? 250 : 2000);
    const answersTimer = window.setInterval(() => {
      void refreshAnswers();
    }, running ? 1000 : 5000);
    const contextTimer = running
      ? window.setInterval(() => {
          void refreshContext();
        }, 1500)
      : null;
    if (!running) {
      sessionStart.current = null;
      setDraft(null);
      draftT0.current.clear();
    }
    return () => {
      window.clearInterval(statusTimer);
      window.clearInterval(answersTimer);
      if (contextTimer !== null) window.clearInterval(contextTimer);
    };
  }, [running, refreshStatus, refreshAnswers, refreshContext]);

  // 新一轮问答进来滚到底部：只跟随「本来就在底部」的情况
  useEffect(() => {
    const el = qaRef.current;
    if (el !== null && stickBottom.current) el.scrollTop = el.scrollHeight;
  }, [answers, draft]);

  /**
   * 总开关：开始 = 悬浮窗 + 双智能体会话一起拉起；停止 = 会话 + 悬浮窗一起收。
   * 悬浮窗开着时主窗口是隐藏的，停止必须把窗口现场恢复，否则用户被困在桌面前。
   */
  const toggleRun = async () => {
    setBusy(true);
    setError(null);
    try {
      if (running) {
        try {
          await iaStop();
        } finally {
          // 会话失败也要收掉悬浮窗、恢复主窗口，窗口现场比报错信息更要紧
          await interviewStop();
          sessionStart.current = null;
          setDraft(null);
        }
      } else {
        // 回答流显示在悬浮窗上：没开就先拉起来，再启动双智能体
        const win = await interviewStatus();
        if (!win.active) await interviewStart();
        try {
          await iaStart({
            outputDevice: outputDevice === "" ? null : outputDevice,
            inputDevice: inputDevice === "" ? null : inputDevice,
            aec,
          });
          sessionStart.current = Date.now();
        } catch (e) {
          // 会话没起来就不能把主窗口留在隐藏状态：收掉悬浮窗恢复现场，再报错
          await interviewStop();
          throw e;
        }
      }
      await refreshStatus();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  /**
   * 防录屏开关：对已存在的悬浮窗立即生效；
   * 悬浮窗没开时只更新后端偏好，下次建窗时套用。
   */
  const toggleCaptureGuard = async () => {
    const next = !captureGuard;
    try {
      const s = await interviewSetCaptureGuard(next);
      if (pageAlive.current) setCaptureGuard(s.captureGuardPref);
    } catch (e) {
      setError(String(e));
    }
  };

  const addNote = async () => {
    const text = note.trim();
    if (text === "") return;
    try {
      await iaContextNote(text);
      setNote("");
      await refreshContext();
    } catch (e) {
      setError(String(e));
    }
  };

  const removeEntry = async (id: number) => {
    try {
      await iaContextRemove(id);
      await refreshContext();
    } catch (e) {
      setError(String(e));
    }
  };

  const clearContext = async () => {
    const ok = await confirmDialog({
      title: "清空上下文",
      message: "清空主上下文？两个智能体将不再记得之前的对话。",
      confirmText: "清空",
      danger: true,
    });
    if (!ok) return;
    try {
      await iaContextClear();
      await refreshContext();
    } catch (e) {
      setError(String(e));
    }
  };

  /**
   * 改悬浮窗外观：写本地存档 + 广播给悬浮窗窗口。
   * 用函数式更新，快速拖动滑块时不会因为闭包拿到旧值而丢中间态。
   */
  const patchOverlayStyle = (patch: Partial<OverlayStyle>) => {
    setOverlayStyle((cur) => {
      const next = { ...cur, ...patch };
      saveOverlayStyle(next);
      void emit(OVERLAY_STYLE_EVENT, next);
      return next;
    });
  };

  const resetOverlayStyle = () => {
    setOverlayStyle(DEFAULT_OVERLAY_STYLE);
    saveOverlayStyle(DEFAULT_OVERLAY_STYLE);
    void emit(OVERLAY_STYLE_EVENT, DEFAULT_OVERLAY_STYLE);
  };

  /* ---------- 派生视图 ---------- */

  const loopback = streamOf(status, "loopback");
  const mic = streamOf(status, "microphone");
  const coordState = status?.coordinatorState ?? "idle";
  const answererState = status?.answererState ?? "idle";
  const sealState = answererState === "answering" ? "answering" : coordState;
  const needConfig =
    config !== null && (!config.coordinator.configured || !config.answerer.configured);

  // 本轮会话里主控切过的段落：来自考官上下文条目，铺到时间轴上
  const sessionSegs = (() => {
    const start = sessionStart.current;
    if (start === null || !running) return [];
    const startSod = Math.floor(start / 1000) % 86400;
    const scale = Math.max(60, status?.seconds ?? 60);
    const items = context
      // partial 是「判为没说完」的半句，紧随其后的 question 会覆盖同一时间位置，
      // 画上去只会和完整段重叠，因此时间轴只呈现已判定的段
      .filter((c) => c.role === "interviewer" && (c.kind === "question" || c.kind === "chat"))
      .map((c) => {
        const sod = sodOf(c.at);
        const offset = sod - startSod;
        return { ...c, offset };
      })
      .filter((c) => c.offset >= 0 && c.offset <= scale + 5)
      .sort((a, b) => a.offset - b.offset);
    return items.map((c, i) => {
      const next = items[i + 1];
      const dur = next !== undefined ? Math.min(6, next.offset - c.offset) : 4;
      return {
        id: c.id,
        offsetPct: Math.min(96, (c.offset / scale) * 100),
        widthPct: Math.max(1.5, (dur / scale) * 100),
        dur,
        isQuestion: c.kind === "question",
        text: c.text,
        at: c.at,
      };
    });
  })();

  return (
    <div className="page icn-page">
      {/* 顶部总控条：返回 + 玉印 + 状态 + 回声消除 + 主开关，压到 78px 一屏放得下 */}
      <section className="icn-top">
        <button className="icn-back" onClick={onBack} aria-label="返回平台列表">
          ‹
        </button>
        <div className={`icn-seal${sealState === "idle" ? " is-still" : ""}`} data-state={sealState}>
          <svg viewBox="0 0 74 74" fill="none" aria-hidden="true">
            <circle cx="37" cy="37" r="34" stroke="url(#icnJade)" strokeWidth="1.5" strokeDasharray="6 9" opacity="0.8" />
            <circle cx="37" cy="37" r="28" stroke="var(--line)" strokeWidth="1" />
          </svg>
          <div className="icn-seal-char">{SEAL_CHAR[sealState] ?? "待"}</div>
        </div>

        <div className="icn-mast-main">
          <h1 className="icn-title">
            双智能体会话
            <span className="icn-tag">INTERVIEW AGENT · V2</span>
          </h1>
          <div className="icn-state-line">
            <span className={`icn-dot${running ? " on" : ""}`} />
            <span>
              主控 <b>{COORD_LABEL[coordState] ?? coordState}</b> · 面试者{" "}
              <b>{ANSWERER_LABEL[answererState] ?? answererState}</b>
            </span>
            <span className="icn-timer">{running ? mmss(status?.seconds ?? 0) : "00:00"}</span>
          </div>
        </div>

        <div className="icn-mast-actions">
          <button type="button" className="icn-act" onClick={() => setStyleOpen(true)}>
            <svg viewBox="0 0 24 24" aria-hidden="true">
              <rect x="3" y="5" width="18" height="14" rx="3" />
              <path d="M3 9.5h18" />
            </svg>
            <span className="icn-act-lb">悬浮窗外观</span>
          </button>
          <button type="button" className="icn-act" onClick={onOpenAgentConfig}>
            <svg viewBox="0 0 24 24" aria-hidden="true">
              <rect x="7" y="7" width="10" height="10" rx="2.5" />
              <path d="M12 3v4M12 17v4M3 12h4M17 12h4" />
            </svg>
            <span className="icn-act-lb">模型配置</span>
          </button>
          <button
            type="button"
            className={`icn-switch${captureGuard ? " on" : ""}`}
            aria-pressed={captureGuard}
            title={
              captureGuard
                ? "已开启：录屏与截图中悬浮窗会被遮掉"
                : "已关闭：录屏可以拍到悬浮窗内容"
            }
            onClick={() => void toggleCaptureGuard()}
          >
            <span className="icn-switch-lb">防录屏</span>
            <span className="icn-track" />
          </button>
          <button
            type="button"
            className={`icn-switch${aec ? " on" : ""}`}
            disabled={running || busy}
            aria-pressed={aec}
            onClick={() => setAec(!aec)}
          >
            <span className="icn-switch-lb">回声消除</span>
            <span className="icn-track" />
          </button>
          <button
            type="button"
            className={`icn-master${running ? " stop" : ""}`}
            disabled={busy || (!running && (outputDevices.length === 0 || inputDevices.length === 0))}
            onClick={() => void toggleRun()}
          >
            {running ? "停止助手" : "开启助手"}
          </button>
        </div>
      </section>

      {error !== null && <p className="ai-err">{error}</p>}
      {status?.error && <p className="ai-err">{status.error}</p>}
      {needConfig && (
        <p className="iv-hint icn-hint">
          两个智能体的模型还没配置全，
          <button type="button" className="link-btn" onClick={onOpenAgentConfig}>
            去「智能体 → 面试助手」填写
          </button>
          ；不配置就开始会直接报错。
        </p>
      )}

      {/* 主网格：三栏一屏——输入源 / 回答流 / 主上下文同时可见 */}
      <div className="icn-body">
        {/* 左栏：输入源 */}
        <section className="icn-panel icn-col">
          <div className="icn-card-head">
            <h2>输入源</h2>
            <span className="icn-sub">
              {running
                ? `${(loopback?.packets ?? 0) + (mic?.packets ?? 0)} packets`
                : "未开始"}
            </span>
          </div>
          <div className="icn-card-body">
            {/* 考官通道：环形电平仪表 */}
            <div className="icn-channel">
              <div className="icn-ch-top">
                <span className="icn-ch-name">环回通道</span>
                <span className="icn-ch-role">考官</span>
                <span className="icn-ch-vad">
                  <span
                    className={`icn-vad-dot${running && (loopback?.level ?? 0) > 80 ? " speaking" : ""}`}
                  />
                  VAD
                </span>
              </div>
              <div className="icn-ch-main">
                <div className="icn-gauge">
                  <svg viewBox="0 0 96 96" width="96" height="96" aria-hidden="true">
                    <circle cx="48" cy="48" r="41" stroke="var(--line)" strokeWidth="7" fill="none" />
                    <circle
                      cx="48" cy="48" r="41" stroke="url(#icnJade)" strokeWidth="7" fill="none"
                      strokeLinecap="round"
                      strokeDasharray={GAUGE_CIRC}
                      strokeDashoffset={GAUGE_CIRC * (1 - Math.min(1, (loopback?.level ?? 0) / 1000))}
                      transform="rotate(-90 48 48)"
                      style={{ transition: "stroke-dashoffset 0.15s linear" }}
                    />
                  </svg>
                  <div className="icn-gauge-val">
                    {Math.round(loopback?.level ?? 0)}
                    <small>dBFS</small>
                  </div>
                </div>
                <div className="icn-ch-meta">
                  <span className="icn-ch-label">设备</span>
                  <select
                    className="icn-dev"
                    value={outputDevice}
                    disabled={running || busy}
                    onChange={(e) => setOutputDevice(e.target.value)}
                  >
                    {outputDevices.length === 0 && <option value="">未发现输出设备</option>}
                    {outputDevices.map((d) => (
                      <option key={d.name} value={d.name}>
                        {d.name}
                        {d.isDefault ? "（默认）" : ""}
                      </option>
                    ))}
                  </select>
                  <div className="icn-ch-row">
                    <span>数据包</span>
                    <b>{loopback?.packets ?? 0}</b>
                  </div>
                  {running && (loopback?.level ?? 0) === 0 && (
                    <span className="icn-muted">数字静音</span>
                  )}
                </div>
              </div>
              <div className="icn-wave">
                <div className="icn-wave-head">
                  <span>电平历史 · 30s</span>
                  <span>0 ── 满量程</span>
                </div>
                <canvas ref={loCanvasRef} width="356" height="34" />
              </div>
            </div>

            {/* 考生通道：竖条电平仪表 */}
            <div className="icn-channel">
              <div className="icn-ch-top">
                <span className="icn-ch-name">麦克风</span>
                <span className="icn-ch-role">考生</span>
                <span className="icn-ch-vad">
                  <span
                    className={`icn-vad-dot${running && (mic?.level ?? 0) > 80 ? " speaking" : ""}`}
                  />
                  VAD
                </span>
              </div>
              <div className="icn-ch-main">
                <div className="icn-vbar">
                  <div
                    className="icn-vbar-fill"
                    style={{ height: `${Math.max(6, Math.min(100, (mic?.level ?? 0) / 10))}%` }}
                  />
                  <div className="icn-vbar-ticks" />
                </div>
                <div className="icn-ch-meta">
                  <span className="icn-ch-label">设备</span>
                  <select
                    className="icn-dev"
                    value={inputDevice}
                    disabled={running || busy}
                    onChange={(e) => setInputDevice(e.target.value)}
                  >
                    {inputDevices.length === 0 && <option value="">未发现输入设备</option>}
                    {inputDevices.map((d) => (
                      <option key={d.name} value={d.name}>
                        {d.name}
                        {d.isDefault ? "（默认）" : ""}
                      </option>
                    ))}
                  </select>
                  <div className="icn-ch-row">
                    <span>数据包</span>
                    <b>{mic?.packets ?? 0}</b>
                  </div>
                  {running && (mic?.level ?? 0) === 0 && (
                    <span className="icn-muted">数字静音</span>
                  )}
                </div>
              </div>
              <div className="icn-wave">
                <div className="icn-wave-head">
                  <span>电平历史 · 30s</span>
                  <span>0 ── 满量程</span>
                </div>
                <canvas ref={micCanvasRef} width="356" height="34" />
              </div>
            </div>

            {/* 会话统计 */}
            <div className="icn-stats">
              <div className="icn-stat">
                <div className="icn-stat-k">已回答</div>
                <div className="icn-stat-v">{answers.length} <small>轮</small></div>
              </div>
              <div className="icn-stat">
                <div className="icn-stat-k">平均响应</div>
                <div className="icn-stat-v">
                  {avgLatency === null ? "—" : avgLatency} <small>s</small>
                </div>
              </div>
              <div className="icn-stat">
                <div className="icn-stat-k">段落数</div>
                <div className="icn-stat-v">{sessionSegs.length} <small>段</small></div>
              </div>
            </div>
          </div>
        </section>

        {/* 中栏：回答流 */}
        <section className="icn-panel icn-col">
          <div className="icn-panel-hd">
            <h2>回答流</h2>
            <span className="icn-panel-n">{answers.length} 轮</span>
          </div>
          {answers.length === 0 && draft === null ? (
            <div className="icn-empty">
              <div className="icn-empty-big">{running ? "聆听考官讲话…" : "待命"}</div>
              考官说完一段话后，主控判定是否为题；
              <br />
              题目会以草稿形式流式显示在这里，回答逐字出现。
            </div>
          ) : (
            <div
              className="icn-qa-stream"
              ref={qaRef}
              onScroll={(e) => {
                const el = e.currentTarget;
                stickBottom.current =
                  el.scrollHeight - el.scrollTop - el.clientHeight < 48;
              }}
            >
              {answers.map((a, i) => (
                <div className="icn-qa" key={`${a.at}-${i}`}>
                  <p className="icn-qa-q">
                    <span className="icn-qa-at">{a.at}</span>
                    {a.question}
                  </p>
                  <p className="icn-qa-a">{a.answer}</p>
                </div>
              ))}
              {draft !== null && (
                <div className="icn-qa draft">
                  <span className="icn-qa-chip">作答中</span>
                  <p className="icn-qa-q">{draft.question}</p>
                  <p className="icn-qa-a">{draft.text === "" ? "思考中…" : draft.text}</p>
                </div>
              )}
            </div>
          )}
        </section>

        {/* 右栏：主上下文（与回答流并排，取消原来的 tab 切换） */}
        <section className="icn-panel icn-col">
          <div className="icn-panel-hd">
            <h2>主上下文</h2>
            <span className="icn-panel-n">{context.length} 条</span>
            <button
              type="button"
              className="icn-clear"
              disabled={context.length === 0}
              onClick={() => void clearContext()}
            >
              清空
            </button>
          </div>
          {context.length === 0 ? (
            <div className="icn-empty">
              <div className="icn-empty-big">还没有记录</div>
              问答会自动记入，也可以在下方写一条备注
            </div>
          ) : (
            <div className="icn-ctx">
              {context.map((c) => (
                <div className="icn-ctx-item" key={c.id}>
                  <div
                    className={`icn-ctx-ava${c.role === "interviewer" ? " is-interviewer" : c.role === "note" ? " is-note" : ""}`}
                  >
                    {c.role === "note" ? "记" : (ROLE_CHAR[c.role] ?? c.role.slice(0, 1))}
                  </div>
                  <div className="icn-ctx-body">
                    <div className="icn-ctx-meta">
                      <span>{c.at}</span>
                      <span className="icn-ctx-kind">{c.kind}</span>
                    </div>
                    <p className="icn-ctx-text">{c.text}</p>
                  </div>
                  <button
                    type="button"
                    className="icn-ctx-del"
                    aria-label="删除这条记录"
                    onClick={() => void removeEntry(c.id)}
                  >
                    ×
                  </button>
                </div>
              ))}
            </div>
          )}
          <div className="icn-note">
            <input
              value={note}
              placeholder="添加备注，如「岗位：前端开发」"
              spellCheck={false}
              onChange={(e) => setNote(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") void addNote();
              }}
            />
            <button type="button" disabled={note.trim() === ""} onClick={() => void addNote()}>
              记下
            </button>
          </div>
        </section>
      </div>

      {/* 段落时间轴：压成底部细条，一屏内永远可见 */}
      <section className="icn-tl">
        <div className="icn-tl-hd">
          <h2>段落时间轴</h2>
          <span className="icn-tl-r">VAD 切段 · 静音 800ms 收尾 · 60s 强切</span>
        </div>
        <div className="icn-tl-track">
          {sessionSegs.map((s) => (
            <div
              key={s.id}
              className={`icn-seg${s.isQuestion ? "" : " chat"}`}
              style={{ left: `${s.offsetPct}%`, width: `${s.widthPct}%` }}
              title={`${s.at} · ${s.dur.toFixed(1)}s · ${s.text}`}
            >
              {s.dur.toFixed(0)}s
            </div>
          ))}
          {sessionSegs.length === 0 && (
            <span className="icn-tl-empty">{running ? "还没有切段" : "会话未开始"}</span>
          )}
        </div>
        <div className="icn-tl-axis">
          <span>0s</span>
          <span>{Math.round(Math.max(60, status?.seconds ?? 60) / 4)}s</span>
          <span>{Math.round(Math.max(60, status?.seconds ?? 60) / 2)}s</span>
          <span>{Math.round((Math.max(60, status?.seconds ?? 60) * 3) / 4)}s</span>
          <span>{Math.max(60, status?.seconds ?? 60)}s</span>
        </div>
        <div className="icn-tl-legend">
          <span>
            <i className="q" />
            判定为题（下发作答）
          </span>
          <span>
            <i className="c" />
            闲聊 / 半句（入上下文）
          </span>
        </div>
      </section>

      <div className="icn-foot">
        <span>
          运行中主窗口自动隐藏 · 连按 <kbd>Esc × 5</kbd> 唤回控制台
        </span>
      </div>

      {/* 悬浮窗外观：不占常驻布局，点开才出现 */}
      {styleOpen && (
        <div className="icn-mask" onClick={() => setStyleOpen(false)}>
          <div className="icn-sheet" onClick={(e) => e.stopPropagation()}>
            <div className="icn-sheet-hd">
              <h2>悬浮窗外观</h2>
              <button
                type="button"
                className="icn-sheet-x"
                aria-label="关闭"
                onClick={() => setStyleOpen(false)}
              >
                ×
              </button>
            </div>

            {/* 预览与真实悬浮窗共用同一套 CSS 变量，所见即所得 */}
            <div className="icn-pv-wrap">
              <div className="icn-pv" style={overlayCssVars(overlayStyle)}>
                <div className="icn-pv-head">
                  <span className="icn-pv-title">面试助手</span>
                  <span className="icn-pv-chip">主控 · 聆听中</span>
                </div>
                <p className="icn-pv-q">16:24 · 请先做一个自我介绍</p>
                <p className="icn-pv-a">
                  面试官您好，我叫林清，华东理工大学计算机系，过去三年做后端开发……
                </p>
              </div>
            </div>

            <div className="icn-sheet-bd">
              <label className="icn-field">
                <span className="icn-field-k">悬浮窗颜色</span>
                <input
                  type="color"
                  className="icn-color"
                  value={overlayStyle.bg}
                  onChange={(e) => patchOverlayStyle({ bg: e.target.value })}
                />
                <span className="icn-field-v">{overlayStyle.bg.toUpperCase()}</span>
              </label>
              <label className="icn-field">
                <span className="icn-field-k">背景不透明度</span>
                <input
                  type="range"
                  className="icn-range"
                  min={0}
                  max={100}
                  value={overlayStyle.bgAlpha}
                  onChange={(e) => patchOverlayStyle({ bgAlpha: Number(e.target.value) })}
                />
                <span className="icn-field-v">{overlayStyle.bgAlpha}%</span>
              </label>
              <label className="icn-field">
                <span className="icn-field-k">文字颜色</span>
                <input
                  type="color"
                  className="icn-color"
                  value={overlayStyle.text}
                  onChange={(e) => patchOverlayStyle({ text: e.target.value })}
                />
                <span className="icn-field-v">{overlayStyle.text.toUpperCase()}</span>
              </label>
              <label className="icn-field">
                <span className="icn-field-k">文字不透明度</span>
                <input
                  type="range"
                  className="icn-range"
                  min={0}
                  max={100}
                  value={overlayStyle.textAlpha}
                  onChange={(e) => patchOverlayStyle({ textAlpha: Number(e.target.value) })}
                />
                <span className="icn-field-v">{overlayStyle.textAlpha}%</span>
              </label>
            </div>

            <div className="icn-sheet-ft">
              <button type="button" className="icn-reset" onClick={resetOverlayStyle}>
                恢复默认
              </button>
              <span className="icn-sheet-tip">改动即时生效，并保存到本机</span>
            </div>
          </div>
        </div>
      )}

      {/* 玉色渐变：仪表与玉环共用 */}
      <svg width="0" height="0" style={{ position: "absolute" }} aria-hidden="true">
        <defs>
          <linearGradient id="icnJade" x1="0%" y1="100%" x2="100%" y2="0%">
            <stop offset="0%" stopColor="#22a06e" />
            <stop offset="60%" stopColor="#3ddc97" />
            <stop offset="100%" stopColor="#a5ecd0" />
          </linearGradient>
        </defs>
      </svg>
    </div>
  );
}
