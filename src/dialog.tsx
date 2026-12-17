import { useCallback, useEffect, useRef, useState } from "react";

/**
 * 应用内统一对话框（Promise 风格）——替代浏览器原生 alert / confirm / prompt。
 *
 * 原生弹窗的问题：标题栏带着「localhost:1420 显示」、样式与系统强绑定、
 * 阻塞主线程、无法定制。本组件把三种语义收进一个队列化的卡片：
 * - confirmDialog  → Promise<boolean>（danger 变体用于删除类操作）
 * - alertDialog    → Promise<void>
 * - promptDialog   → Promise<string | null>（Esc = 取消，Enter = 确认）
 *
 * <DialogHost /> 挂在 App 根部，负责渲染与键盘焦点；队列化保证多个请求按序展示。
 */

export interface ConfirmOptions {
  /** 卡片标题（缺省按 danger 取「请确认」/「提示」） */
  title?: string;
  /** 正文，支持 \n 换行 */
  message: string;
  /** 确认键文案（缺省「确定」） */
  confirmText?: string;
  /** 取消键文案（缺省「取消」） */
  cancelText?: string;
  /** 危险操作：确认键变红，用于删除/清空/不可撤销类 */
  danger?: boolean;
}

interface PromptOptions {
  title?: string;
  message?: string;
  /** 输入框初始值（自动全选便于覆盖） */
  value?: string;
  placeholder?: string;
}

type Request =
  | { kind: "confirm"; opts: ConfirmOptions; resolve: (v: boolean) => void }
  | { kind: "alert"; opts: ConfirmOptions; resolve: () => void }
  | { kind: "prompt"; opts: PromptOptions; resolve: (v: string | null) => void };

let queue: Request[] = [];
let listeners = new Set<() => void>();

function enqueue(req: Request) {
  queue = [...queue, req];
  listeners.forEach((l) => l());
}

function dequeue() {
  queue = queue.slice(1);
  listeners.forEach((l) => l());
}

export function confirmDialog(opts: ConfirmOptions): Promise<boolean> {
  return new Promise((resolve) => enqueue({ kind: "confirm", opts, resolve }));
}

export function alertDialog(opts: ConfirmOptions): Promise<void> {
  return new Promise((resolve) => enqueue({ kind: "alert", opts, resolve }));
}

export function promptDialog(opts: PromptOptions): Promise<string | null> {
  return new Promise((resolve) => enqueue({ kind: "prompt", opts, resolve }));
}

/** 全局唯一对话框宿主：挂一次即可（App 根部） */
export function DialogHost() {
  const [, bump] = useState(0);
  useEffect(() => {
    const l = () => bump((n) => n + 1);
    listeners.add(l);
    return () => {
      listeners.delete(l);
    };
  }, []);
  const req = queue[0];
  if (!req) return null;
  return <DialogCard key={`${req.kind}-${queue.length}`} req={req} onSettled={dequeue} />;
}

function DialogCard({ req, onSettled }: { req: Request; onSettled: () => void }) {
  // settled 防抖：resolve 只发一次，随后播放退场（不做逐帧动画，直接卸载足够干净）
  const settled = useRef(false);
  const settle = useCallback(
    (run: () => void) => {
      if (settled.current) return;
      settled.current = true;
      run();
      onSettled();
    },
    [onSettled],
  );
  // Esc = 取消 / 关闭；Enter = 确认（prompt 时由输入框处理）
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        settle(() => {
          if (req.kind === "confirm") req.resolve(false);
          else if (req.kind === "alert") req.resolve();
          else req.resolve(null);
        });
      } else if (e.key === "Enter" && req.kind !== "prompt") {
        e.stopPropagation();
        settle(() => {
          if (req.kind === "confirm") req.resolve(true);
          else req.resolve();
        });
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [req, settle]);

  if (req.kind === "prompt") {
    return <PromptCard opts={req.opts} onDone={(v) => settle(() => req.resolve(v))} />;
  }
  const isDanger = req.kind === "confirm" && req.opts.danger;
  return (
    <div className="dlg-mask" role="dialog" aria-modal="true" onClick={() => settle(() => {
      if (req.kind === "confirm") req.resolve(false);
      else req.resolve();
    })}>
      <div className="dlg-card" onClick={(e) => e.stopPropagation()}>
        <h3 className={isDanger ? "dlg-title dlg-danger" : "dlg-title"}>
          {req.opts.title ?? (isDanger ? "请确认" : "提示")}
        </h3>
        <p className="dlg-body">{req.opts.message}</p>
        <div className="dlg-actions">
          {req.kind === "confirm" && (
            <button
              type="button"
              className="dlg-btn"
              autoFocus
              onClick={() => settle(() => req.resolve(false))}
            >
              {req.opts.cancelText ?? "取消"}
            </button>
          )}
          <button
            type="button"
            className={isDanger ? "dlg-btn dlg-primary dlg-danger" : "dlg-btn dlg-primary"}
            onClick={() => settle(() => {
              if (req.kind === "confirm") req.resolve(true);
              else req.resolve();
            })}
          >
            {req.opts.confirmText ?? (isDanger ? "删除" : "确定")}
          </button>
        </div>
      </div>
    </div>
  );
}

function PromptCard({ opts, onDone }: { opts: PromptOptions; onDone: (v: string | null) => void }) {
  const [value, setValue] = useState(opts.value ?? "");
  const inputRef = useRef<HTMLInputElement | null>(null);
  useEffect(() => {
    // 挂载即聚焦并全选：重命名场景直接打字就能覆盖旧名
    const t = setTimeout(() => {
      inputRef.current?.focus();
      inputRef.current?.select();
    }, 30);
    return () => clearTimeout(t);
  }, []);
  return (
    <div className="dlg-mask" role="dialog" aria-modal="true" onClick={() => onDone(null)}>
      <div className="dlg-card" onClick={(e) => e.stopPropagation()}>
        <h3 className="dlg-title">{opts.title ?? "输入"}</h3>
        {opts.message ? <p className="dlg-body">{opts.message}</p> : null}
        <input
          ref={inputRef}
          className="dlg-input"
          value={value}
          placeholder={opts.placeholder}
          onChange={(e) => setValue(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              onDone(value);
            } else if (e.key === "Escape") {
              e.preventDefault();
              onDone(null);
            }
          }}
        />
        <div className="dlg-actions">
          <button type="button" className="dlg-btn" onClick={() => onDone(null)}>
            取消
          </button>
          <button type="button" className="dlg-btn dlg-primary" onClick={() => onDone(value)}>
            确定
          </button>
        </div>
      </div>
    </div>
  );
}
