import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import type { AnswerFlow, AnswerPartial, IaStatus } from "../types";
import { iaAnswers, iaStatus } from "../api";
import {
  loadOverlayStyle,
  overlayCssVars,
  OVERLAY_STYLE_EVENT,
  type OverlayStyle,
} from "../overlayStyle";

/** 悬浮窗只显示最近几轮问答：再早的看主窗口的控制台 */
const OVERLAY_MAX_ROUNDS = 4;
/**
 * 轮询周期。事件推送负责即时性，但 Rust 侧 emit_to
 * 失败是静默的——轮询是兜底通道，保证回答最终一定显示出来。
 */
const POLL_MS = 800;

const COORD_LABEL: Record<string, string> = {
  listening: "聆听中",
  analyzing: "分析中",
  idle: "空闲",
};

const ANSWERER_LABEL: Record<string, string> = {
  answering: "作答中",
  idle: "空闲",
};

/**
 * 面试助手的悬浮窗内容。
 *
 * 这个组件只在 `interview-overlay` 窗口里渲染：Rust 侧建窗时注入
 * `window.__interviewOverlay = true`，`main.tsx` 据此跳过 App / UpdateGate，
 * 所以这里不会触发登录自检、更新检查等任何 IPC。
 *
 * 信息分三层显示：
 * 1. 顶栏 —— 会话状态（主控聆听/分析、面试者作答/空闲）；
 * 2. 错误条 —— 会话级错误（模型调用失败等）；
 * 3. 回答流 —— 最近 4 轮问答；作答中的问题以「草稿」形式增量显示，
 *    答完由完整列表接管。
 *
 * 数据双通道：事件推送为主，轮询（iaAnswers / iaStatus）兜底，
 * 与主窗口控制台同一套节奏。
 */
export default function InterviewOverlay() {
  const [status, setStatus] = useState<IaStatus | null>(null);
  const [answers, setAnswers] = useState<AnswerFlow[]>([]);
  const [draft, setDraft] = useState<AnswerPartial | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);
  /** 外观设置：挂载时读一次本地存档，之后靠事件实时更新 */
  const [style, setStyle] = useState<OverlayStyle>(() => loadOverlayStyle());

  useEffect(() => {
    // 控制台调完滑块立刻广播到这边，运行中的悬浮窗不需要重开会话
    const unStyle = listen<OverlayStyle>(OVERLAY_STYLE_EVENT, (event) => {
      setStyle(event.payload);
    });
    return () => {
      void unStyle.then((off) => off());
    };
  }, []);

  useEffect(() => {
    // 窗口本身是透明的，页面背景必须也透明，否则会盖住桌面
    document.documentElement.classList.add("interview-overlay-root");
    // 建窗瞬间可能错过推送：挂载先补拉一轮
    void iaAnswers()
      .then(setAnswers)
      .catch(() => {});
    void iaStatus()
      .then(setStatus)
      .catch(() => {});
    const unAnswers = listen<AnswerFlow[]>("interview://answer", (event) => {
      setAnswers(event.payload);
      setDraft(null);
    });
    const unPartial = listen<AnswerPartial>("interview://answer-partial", (event) => {
      setDraft(event.payload);
    });
    const timer = window.setInterval(() => {
      void iaStatus()
        .then((next) => {
          setStatus(next);
          // 会话停了或出错时草稿没有归宿，直接收掉
          if (!next.running || next.error !== null) setDraft(null);
        })
        .catch(() => {});
      void iaAnswers()
        .then((list) => {
          setAnswers(list);
          // 完整列表里出现了草稿同题的答案：草稿使命完成
          setDraft((cur) => {
            if (cur === null) return null;
            const last = list[list.length - 1];
            return last !== undefined && last.question === cur.question ? null : cur;
          });
        })
        .catch(() => {});
    }, POLL_MS);
    return () => {
      document.documentElement.classList.remove("interview-overlay-root");
      window.clearInterval(timer);
      void unAnswers.then((off) => off());
      void unPartial.then((off) => off());
    };
  }, []);

  // 新一轮问答 / 草稿增量进来滚到底部：最新内容要始终可见
  useEffect(() => {
    const el = listRef.current;
    if (el !== null) el.scrollTop = el.scrollHeight;
  }, [answers, draft]);

  const visible = answers.slice(-OVERLAY_MAX_ROUNDS);
  const running = status?.running ?? false;
  const coordState = status?.coordinatorState ?? "idle";
  const answererState = status?.answererState ?? "idle";

  return (
    <div className="interview-overlay-panel" style={overlayCssVars(style)}>
      <div className="ov-head">
        <span className="ov-head-title">面试助手</span>
        <span className={`ov-chip is-${coordState}`}>
          主控 · {COORD_LABEL[coordState] ?? coordState}
        </span>
        <span className={`ov-chip is-${answererState}`}>
          面试者 · {ANSWERER_LABEL[answererState] ?? answererState}
        </span>
      </div>
      {status?.error && <p className="ov-err">{status.error}</p>}
      {visible.length > 0 || draft !== null ? (
        <div className="ov-answers" ref={listRef}>
          {visible.map((a, i) => (
            <div className="ov-qa" key={`${a.at}-${i}`}>
              <p className="ov-qa-q">
                <span className="ov-qa-at">{a.at}</span>
                {a.question}
              </p>
              <p className="ov-qa-a">{a.answer}</p>
            </div>
          ))}
          {draft !== null && (
            <div className="ov-qa ov-draft">
              <p className="ov-qa-q">{draft.question}</p>
              <p className="ov-qa-a">{draft.text === "" ? "思考中…" : draft.text}</p>
            </div>
          )}
        </div>
      ) : (
        <p className="ov-empty">{running ? "聆听考官讲话…" : "这是一个悬浮窗"}</p>
      )}
    </div>
  );
}
