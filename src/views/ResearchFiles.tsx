import { useCallback, useEffect, useState } from "react";
import {
  researchDeleteFile,
  researchListDir,
  researchRenameFile,
  researchReveal,
} from "../api";
import { confirmDialog, promptDialog } from "../dialog";
import type { ResearchFsEntry } from "../types";

interface IconSpec {
  label: string;
  color: string;
}

const EXT_ICONS: Record<string, IconSpec> = {
  py: { label: "PY", color: "#3776AB" },
  pyi: { label: "PY", color: "#3776AB" },
  ipynb: { label: "NB", color: "#F37626" },
  rs: { label: "RS", color: "#C96B3B" },
  js: { label: "JS", color: "#C9A227" },
  mjs: { label: "JS", color: "#C9A227" },
  cjs: { label: "JS", color: "#C9A227" },
  jsx: { label: "JX", color: "#3FA9C9" },
  ts: { label: "TS", color: "#2176C7" },
  tsx: { label: "TX", color: "#2176C7" },
  json: { label: "{}", color: "#C19614" },
  jsonl: { label: "{}", color: "#C19614" },
  html: { label: "<>", color: "#D94F2B" },
  htm: { label: "<>", color: "#D94F2B" },
  css: { label: "#", color: "#1B7FC4" },
  scss: { label: "SC", color: "#C76494" },
  sass: { label: "SC", color: "#C76494" },
  less: { label: "LS", color: "#5B7FBF" },
  md: { label: "MD", color: "#2F8FD6" },
  markdown: { label: "MD", color: "#2F8FD6" },
  txt: { label: "TXT", color: "#687982" },
  log: { label: "LOG", color: "#687982" },
  csv: { label: "CSV", color: "#2B9B69" },
  tsv: { label: "TSV", color: "#2B9B69" },
  yaml: { label: "YML", color: "#8B5CF6" },
  yml: { label: "YML", color: "#8B5CF6" },
  toml: { label: "TOML", color: "#8B5CF6" },
  ini: { label: "CFG", color: "#7A6BD6" },
  conf: { label: "CFG", color: "#7A6BD6" },
  cfg: { label: "CFG", color: "#7A6BD6" },
  env: { label: "ENV", color: "#6F8F4E" },
  sh: { label: "SH", color: "#3E9B44" },
  bash: { label: "SH", color: "#3E9B44" },
  zsh: { label: "SH", color: "#3E9B44" },
  ps1: { label: "PS", color: "#2F6FB7" },
  bat: { label: "BAT", color: "#6F8792" },
  cmd: { label: "CMD", color: "#6F8792" },
  c: { label: "C", color: "#4E8DCC" },
  h: { label: "H", color: "#6C88B8" },
  cpp: { label: "C++", color: "#0067C0" },
  cc: { label: "C++", color: "#0067C0" },
  cxx: { label: "C++", color: "#0067C0" },
  hpp: { label: "C++", color: "#0067C0" },
  hh: { label: "C++", color: "#0067C0" },
  cs: { label: "C#", color: "#7B3FA0" },
  java: { label: "JV", color: "#C9483A" },
  kt: { label: "KT", color: "#8A6BE0" },
  kts: { label: "KT", color: "#8A6BE0" },
  go: { label: "GO", color: "#12A7B8" },
  rb: { label: "RB", color: "#C7443E" },
  php: { label: "PHP", color: "#7377BF" },
  swift: { label: "SW", color: "#E8623A" },
  scala: { label: "SC", color: "#C84B3F" },
  lua: { label: "LUA", color: "#3B4FA8" },
  r: { label: "R", color: "#3C7FC4" },
  dart: { label: "DT", color: "#1783C9" },
  sql: { label: "SQL", color: "#D9891F" },
  xml: { label: "XML", color: "#C9783A" },
  xsl: { label: "XML", color: "#C9783A" },
  lean: { label: "LEAN", color: "#6D5BD0" },
  tex: { label: "TEX", color: "#2F8F6B" },
  latex: { label: "TEX", color: "#2F8F6B" },
  bib: { label: "BIB", color: "#5F8F38" },
  pdf: { label: "PDF", color: "#D93B30" },
  doc: { label: "DOC", color: "#2F6DB0" },
  docx: { label: "DOC", color: "#2F6DB0" },
  rtf: { label: "DOC", color: "#2F6DB0" },
  odt: { label: "DOC", color: "#2F6DB0" },
  ppt: { label: "PPT", color: "#D65A2E" },
  pptx: { label: "PPT", color: "#D65A2E" },
  xls: { label: "XLS", color: "#218A5B" },
  xlsx: { label: "XLS", color: "#218A5B" },
  png: { label: "IMG", color: "#8B5CF6" },
  jpg: { label: "IMG", color: "#8B5CF6" },
  jpeg: { label: "IMG", color: "#8B5CF6" },
  gif: { label: "IMG", color: "#8B5CF6" },
  webp: { label: "IMG", color: "#8B5CF6" },
  bmp: { label: "IMG", color: "#8B5CF6" },
  ico: { label: "IMG", color: "#8B5CF6" },
  tiff: { label: "IMG", color: "#8B5CF6" },
  svg: { label: "SVG", color: "#D89A20" },
  zip: { label: "ZIP", color: "#8A6D3B" },
  rar: { label: "ZIP", color: "#8A6D3B" },
  "7z": { label: "ZIP", color: "#8A6D3B" },
  tar: { label: "ZIP", color: "#8A6D3B" },
  gz: { label: "ZIP", color: "#8A6D3B" },
  bz2: { label: "ZIP", color: "#8A6D3B" },
  exe: { label: "BIN", color: "#6B7280" },
  dll: { label: "BIN", color: "#6B7280" },
  so: { label: "BIN", color: "#6B7280" },
  dylib: { label: "BIN", color: "#6B7280" },
  bin: { label: "BIN", color: "#6B7280" },
  lock: { label: "LCK", color: "#7C8C85" },
  mp3: { label: "AUD", color: "#D97706" },
  wav: { label: "AUD", color: "#D97706" },
  flac: { label: "AUD", color: "#D97706" },
  m4a: { label: "AUD", color: "#D97706" },
  mp4: { label: "VID", color: "#7C3AED" },
  mov: { label: "VID", color: "#7C3AED" },
  mkv: { label: "VID", color: "#7C3AED" },
  avi: { label: "VID", color: "#7C3AED" },
  webm: { label: "VID", color: "#7C3AED" },
};

const BASE_ICONS: Record<string, IconSpec> = {
  dockerfile: { label: "DK", color: "#2496ED" },
  makefile: { label: "MK", color: "#6D8086" },
  license: { label: "KEY", color: "#C69A16" },
  licence: { label: "KEY", color: "#C69A16" },
  ".gitignore": { label: "GIT", color: "#E2573A" },
  ".gitattributes": { label: "GIT", color: "#E2573A" },
  ".dockerignore": { label: "DK", color: "#2496ED" },
  ".env": { label: "ENV", color: "#6F8F4E" },
  ".editorconfig": { label: "CFG", color: "#7A6BD6" },
  ".npmrc": { label: "NPM", color: "#C7443E" },
  ".prettierrc": { label: "PRT", color: "#C19614" },
};

function fileIconSpec(name: string): IconSpec {
  const lower = name.toLowerCase();
  if (BASE_ICONS[lower]) return BASE_ICONS[lower];
  if (lower.startsWith("license.") || lower.startsWith("licence.")) {
    return BASE_ICONS.license;
  }
  if (lower.startsWith("dockerfile.")) return BASE_ICONS.dockerfile;
  if (lower.startsWith("makefile.")) return BASE_ICONS.makefile;
  const idx = lower.lastIndexOf(".");
  const ext = idx >= 0 ? lower.slice(idx + 1) : "";
  if (ext && EXT_ICONS[ext]) return EXT_ICONS[ext];
  return { label: ext ? ext.slice(0, 4).toUpperCase() : "FILE", color: "#7B8A83" };
}

function FileTypeIcon({ name }: { name: string }) {
  const spec = fileIconSpec(name);
  const size =
    spec.label.length <= 1 ? 7.2 : spec.label.length === 2 ? 5.8 : spec.label.length === 3 ? 4.7 : 3.9;
  return (
    <svg viewBox="0 0 22 22" width="18" height="18" aria-hidden="true">
      <path
        d="M4.4 2.4h8.2L18.2 7.8v11.2c0 .8-.6 1.4-1.4 1.4H5.8c-.8 0-1.4-.6-1.4-1.4V3.8c0-.8.6-1.4 1.4-1.4z"
        fill={spec.color}
        fillOpacity="0.10"
        stroke={spec.color}
        strokeWidth="1.15"
        strokeLinejoin="round"
      />
      <path
        d="M12.6 2.4v5.4h5.6"
        fill={spec.color}
        fillOpacity="0.24"
        stroke={spec.color}
        strokeWidth="1.05"
        strokeLinejoin="round"
      />
      <text
        x="10.7"
        y="16.2"
        textAnchor="middle"
        fill={spec.color}
        fontSize={size}
        fontWeight="750"
        fontFamily="ui-monospace, SFMono-Regular, Consolas, monospace"
      >
        {spec.label}
      </text>
    </svg>
  );
}

function FolderIcon({ open }: { open: boolean }) {
  if (open) {
    return (
      <svg viewBox="0 0 22 22" width="18" height="18" aria-hidden="true">
        <path
          d="M2.8 6.1c0-.8.6-1.4 1.4-1.4h4.1l1.7 2h7.8c.8 0 1.4.6 1.4 1.4v1.4H6.2c-1 0-1.8.6-2.1 1.5L2.8 16.8V6.1z"
          fill="currentColor"
          fillOpacity="0.10"
          stroke="currentColor"
          strokeWidth="1.45"
          strokeLinejoin="round"
        />
        <path
          d="M4.2 10.6h15c.5 0 .9.5.8 1l-1.5 5.6c-.1.4-.5.7-.9.7H3.8c-.6 0-1-.5-.9-1.1l1.3-6.2z"
          fill="currentColor"
          fillOpacity="0.16"
          stroke="currentColor"
          strokeWidth="1.45"
          strokeLinejoin="round"
        />
      </svg>
    );
  }
  return (
    <svg viewBox="0 0 22 22" width="18" height="18" aria-hidden="true">
      <path
        d="M2.8 6.1c0-.8.6-1.4 1.4-1.4h4.1l1.7 2h7.8c.8 0 1.4.6 1.4 1.4v7.4c0 .8-.6 1.4-1.4 1.4H4.2c-.8 0-1.4-.6-1.4-1.4V6.1z"
        fill="currentColor"
        fillOpacity="0.10"
        stroke="currentColor"
        strokeWidth="1.45"
        strokeLinejoin="round"
      />
      <path
        d="M2.8 8.2h16.4"
        stroke="currentColor"
        strokeWidth="1.25"
        strokeLinecap="round"
        opacity="0.5"
      />
    </svg>
  );
}

function ChevronIcon() {
  return (
    <svg className="ra-f-chev" viewBox="0 0 16 16" width="12" height="12" aria-hidden="true">
      <path
        d="m6 3.5 4.5 4.5L6 12.5"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.7"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

interface Props {
  sessionId: string;
  /** 双击/右键「打开」文件时通知宿主（B2 由中间工具区接手） */
  onOpenFile?: (rel: string, name: string) => void;
  /** 文件被增删改后通知宿主（编辑器页签联动） */
  onFsChanged?: () => void;
  /** 供外部（编辑器保存后）触发刷新：变化时重新加载根目录 */
  refreshKey?: number;
}

/** 会话工程文件夹的资源管理器树（懒加载 + 右键菜单） */
export default function ResearchFiles({ sessionId, onOpenFile, onFsChanged, refreshKey }: Props) {
  const [children, setChildren] = useState<Map<string, ResearchFsEntry[]>>(new Map());
  const [expanded, setExpanded] = useState<Set<string>>(new Set([""]));
  const [menu, setMenu] = useState<{ x: number; y: number; rel: string; entry: ResearchFsEntry } | null>(null);
  const [error, setError] = useState("");

  const load = useCallback(
    (rel: string) => {
      void researchListDir(sessionId, rel)
        .then((list) => {
          setChildren((m) => {
            const next = new Map(m);
            next.set(rel, list);
            return next;
          });
        })
        .catch((e) => setError(String(e)));
    },
    [sessionId],
  );

  useEffect(() => {
    // 会话切换或外部刷新：重置树，根目录重新加载
    setExpanded(new Set([""]));
    setChildren(new Map());
    load("");
  }, [sessionId, refreshKey, load]);

  const toggle = (rel: string, entry: ResearchFsEntry) => {
    if (!entry.is_dir) return;
    setExpanded((s) => {
      const next = new Set(s);
      if (next.has(rel)) next.delete(rel);
      else {
        next.add(rel);
        if (!children.has(rel)) load(rel);
      }
      return next;
    });
  };

  const closeMenu = () => setMenu(null);
  useEffect(() => {
    if (!menu) return;
    window.addEventListener("click", closeMenu);
    return () => window.removeEventListener("click", closeMenu);
  }, [menu]);

  const act = (fn: () => Promise<unknown>, parentRel: string) => {
    void fn()
      .then(() => {
        load(parentRel);
        onFsChanged?.();
      })
      .catch((e) => setError(String(e)));
  };

  const parentOf = (rel: string) => {
    const i = rel.lastIndexOf("/");
    return i === -1 ? "" : rel.slice(0, i);
  };

  const renderRows = (rel: string, depth: number): React.ReactNode[] => {
    const list = children.get(rel);
    if (list === undefined) {
      return depth === 0 ? [<div key="loading" className="ra-f-loading">读取中…</div>] : [];
    }
    return list.flatMap((entry) => {
      const childRel = rel ? `${rel}/${entry.name}` : entry.name;
      const open = expanded.has(childRel);
      const rows: React.ReactNode[] = [
        <div
          key={childRel}
          className={`ra-f-row ${entry.is_dir ? "is-dir" : ""} ${open && entry.is_dir ? "open" : ""}`}
          style={{ paddingLeft: 8 + depth * 15 }}
          onClick={() => toggle(childRel, entry)}
          onDoubleClick={() => !entry.is_dir && onOpenFile?.(childRel, entry.name)}
          onContextMenu={(e) => {
            e.preventDefault();
            setMenu({ x: e.clientX, y: e.clientY, rel: childRel, entry });
          }}
        >
          {entry.is_dir ? <ChevronIcon /> : <span className="ra-f-chev-spacer" />}
          <span className="ra-f-ico">
            {entry.is_dir ? <FolderIcon open={open} /> : <FileTypeIcon name={entry.name} />}
          </span>
          <span className="ra-f-name" title={childRel}>{entry.name}</span>
        </div>,
      ];
      if (entry.is_dir && open) rows.push(...renderRows(childRel, depth + 1));
      return rows;
    });
  };

  return (
    <div className="ra-files" onContextMenu={(e) => e.preventDefault()}>
      <div className="ra-f-root">
        <span>会话工作区</span>
        <button
          type="button"
          title="刷新"
          aria-label="刷新文件列表"
          onClick={() => {
            load("");
            setExpanded(new Set([""]));
          }}
        >
          <svg viewBox="0 0 20 20" width="13" height="13" aria-hidden="true">
            <path
              d="M15.4 8.2A5.7 5.7 0 1 0 16 11.5M15.8 4.6v3.8H12"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.7"
              strokeLinecap="round"
              strokeLinejoin="round"
            />
          </svg>
        </button>
      </div>
      {error && <div className="ra-f-error">{error}</div>}
      <div className="ra-f-tree">{renderRows("", 0)}</div>
      {menu && (
        <div className="ra-f-menu" style={{ left: menu.x, top: menu.y }}>
          {!menu.entry.is_dir && (
            <button type="button" onClick={() => { onOpenFile?.(menu.rel, menu.entry.name); closeMenu(); }}>
              打开
            </button>
          )}
          <button
            type="button"
            onClick={() => { void researchReveal(sessionId, menu.rel).catch((e) => setError(String(e))); closeMenu(); }}
          >
            使用系统资源管理器打开
          </button>
          <button
            type="button"
            onClick={() => {
              void promptDialog({ title: "重命名", value: menu.entry.name }).then((name) => {
                if (name && name.trim() && name !== menu.entry.name) {
                  act(() => researchRenameFile(sessionId, menu.rel, name.trim()), parentOf(menu.rel));
                }
              });
              closeMenu();
            }}
          >
            重命名
          </button>
          <button
            type="button"
            className="danger"
            onClick={() => {
              void confirmDialog({
                title: "删除",
                message: `删除「${menu.entry.name}」？${menu.entry.is_dir ? "目录内全部内容将一并删除。" : ""}`,
                confirmText: "删除",
                danger: true,
              }).then((ok) => {
                if (ok) {
                  act(() => researchDeleteFile(sessionId, menu.rel), parentOf(menu.rel));
                }
              });
              closeMenu();
            }}
          >
            删除
          </button>
        </div>
      )}
    </div>
  );
}
