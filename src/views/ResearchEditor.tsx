import { useEffect, useRef, useState } from "react";
import { researchReadFile, researchWriteFile } from "../api";

/** Monaco worker（Vite ?worker 导入；编辑器核心 = vscode 编辑器源码提取版） */
// eslint-disable-next-line @typescript-eslint/no-explicit-any
let monacoReady: Promise<any> | null = null;
// eslint-disable-next-line @typescript-eslint/no-explicit-any
function loadMonaco(): Promise<any> {
  if (!monacoReady) {
    monacoReady = (async () => {
      const [{ default: editorWorker }, { default: jsonWorker }] = await Promise.all([
        // 子路径必须走 package.json exports 的映射（"./*" → "./esm/vs/*.js"），
        // 带 esm/vs 前缀的写法会被映射到不存在的双重路径，Vite 扫描直接报错
        import("monaco-editor/editor/editor.worker?worker"),
        import("monaco-editor/language/json/json.worker?worker"),
      ]);
      (self as unknown as { MonacoEnvironment: unknown }).MonacoEnvironment = {
        // eslint-disable-next-line @typescript-eslint/no-explicit-any
        getWorker(_id: string, label: string) {
          if (label === "json") return new jsonWorker();
          return new editorWorker();
        },
      };
      return await import("monaco-editor");
    })();
  }
  return monacoReady;
}

/** 扩展名 → Monaco 语言 */
function langOf(name: string): string {
  const ext = name.includes(".") ? name.split(".").pop()!.toLowerCase() : "";
  if (ext === "md") return "markdown";
  if (ext === "py") return "python";
  if (ext === "json") return "json";
  if (ext === "lean") return "lean";
  if (ext === "js" || ext === "mjs") return "javascript";
  if (ext === "ts" || ext === "tsx") return "typescript";
  return "plaintext";
}

interface Props {
  sessionId: string;
  /** 打开的文件（相对路径）与显示名 */
  tabs: { rel: string; name: string }[];
  activeRel: string | null;
  onSelect: (rel: string) => void;
  onClose: (rel: string) => void;
  /** 保存成功后通知宿主（刷新文件树） */
  onSaved: () => void;
}

/** Monaco 编辑器：多页签，每个文件一个 model；Ctrl+S 保存回工程文件夹 */
export default function ResearchEditor({ sessionId, tabs, activeRel, onSelect, onClose, onSaved }: Props) {
  const host = useRef<HTMLDivElement>(null);
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const ed = useRef<any>(null);
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const models = useRef<Map<string, any>>(new Map());
  const active = useRef<string | null>(null);
  const [status, setStatus] = useState("");
  const [ready, setReady] = useState(false);

  // 创建编辑器（一次）；Lean 语法在这里注册
  useEffect(() => {
    let disposed = false;
    void loadMonaco().then((monaco) => {
      if (disposed || !host.current) return;
      if (!monaco.languages.getLanguages().some((l: { id: string }) => l.id === "lean")) {
        monaco.languages.register({ id: "lean" });
        monaco.languages.setMonarchTokensProvider("lean", {
          tokenizer: {
            root: [
              [/--.*$/, "comment"],
              [/^-{2,}/, "comment"],
              [/"(?:[^"\\]|\\.)*"/, "string"],
              [/\b(theorem|lemma|def|abbrev|instance|structure|inductive|namespace|end|import|open|apply|exact|rfl|intro|simp|rw|constructor|cases|induction|have|show|by|where|let|fun|Type|Prop|Nat|Int|Float|Bool|String|List)\b/, "keyword"],
              [/\b[A-Z][A-Za-z0-9_']*\b/, "type"],
              [/\b\d+(?:\.\d+)?\b/, "number"],
            ],
          },
        });
      }
      ed.current = monaco.editor.create(host.current, {
        // 没打开任何文件时不给编辑器塞空 model（否则空态也显示一个行号"1"的空副本）
        model: null,
        theme: "vs",
        fontFamily: "'Cascadia Code', Consolas, monospace",
        fontSize: 13.5,
        minimap: { enabled: true, scale: 1 },
        automaticLayout: true,
        scrollBeyondLastLine: false,
      });
      // Ctrl+S 保存当前文件
      ed.current.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyS, () => {
        const rel = active.current;
        const model = rel ? models.current.get(rel) : null;
        if (!rel || !model) return;
        void researchWriteFile(sessionId, rel, model.getValue())
          .then(() => {
            setStatus(`已保存 · ${new Date().toLocaleTimeString()}`);
            onSaved();
          })
          .catch((e) => setStatus(`保存失败：${String(e)}`));
      });
      setReady(true);
    });
    return () => {
      disposed = true;
      ed.current?.dispose?.();
      ed.current = null;
      models.current.clear();
    };
  }, [sessionId, onSaved]);

  // 页签与内容切换：每个 rel 一个 model，model 缓存跨页签复用（未保存内容不丢）
  useEffect(() => {
    if (!ready) return;
    void loadMonaco().then(async (monaco) => {
      if (!activeRel) {
        ed.current?.setModel?.(null);
        active.current = null;
        return;
      }
      let model = models.current.get(activeRel);
      if (!model) {
        try {
          const { content } = await researchReadFile(sessionId, activeRel);
          model = monaco.editor.createModel(content, langOf(activeRel));
          model.onDidChangeContent(() => setStatus("未保存"));
          models.current.set(activeRel, model);
        } catch (e) {
          setStatus(`读取失败：${String(e)}`);
          return;
        }
      }
      active.current = activeRel;
      ed.current.setModel(model);
    });
  }, [activeRel, ready, sessionId]);

  return (
    <div className="ra-ed">
      <div className="ra-ed-tabs">
        {tabs.map((t) => (
          <div
            key={t.rel}
            className={`ra-ed-tab ${t.rel === activeRel ? "on" : ""}`}
            onClick={() => onSelect(t.rel)}
            title={t.rel}
          >
            <span>{t.name}</span>
            <button
              type="button"
              className="ra-ed-close"
              onClick={(e) => {
                e.stopPropagation();
                onClose(t.rel);
              }}
            >
              ×
            </button>
          </div>
        ))}
        {tabs.length === 0 && <span className="ra-ed-hint">从右侧「文件」树双击打开脚本或笔记源码</span>}
      </div>
      <div ref={host} className="ra-ed-host" />
      <div className="ra-ed-status">{status || "Ctrl+S 保存"}</div>
    </div>
  );
}
