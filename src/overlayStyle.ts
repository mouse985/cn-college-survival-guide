import type { CSSProperties } from "react";
import { getItem, setItem } from "./qqstore";

/**
 * 悬浮窗外观：背景与文字两套颜色 + 各自不透明度。
 *
 * 悬浮窗窗口在 Rust 侧是 transparent(true)，看不到任何窗口底色，
 * 所以这些值直接折算成 CSS 变量画在面板上即可，不需要改窗口属性。
 */
export interface OverlayStyle {
  /** 面板背景色，#rrggbb */
  bg: string;
  /** 背景不透明度 0-100 */
  bgAlpha: number;
  /** 正文字色，#rrggbb */
  text: string;
  /** 文字不透明度 0-100（次级文字按比例降低） */
  textAlpha: number;
}

/** 两个窗口同 origin，localStorage 是共享的：控制台写、悬浮窗读 */export const OVERLAY_STYLE_KEY = "qingqian.interview.overlay-style";

/** 控制台改完立刻广播，运行中的悬浮窗收到即应用，不必重开会话 */
export const OVERLAY_STYLE_EVENT = "interview://overlay-style";

export const DEFAULT_OVERLAY_STYLE: OverlayStyle = {
  bg: "#0e1512",
  bgAlpha: 55,
  text: "#e9f3ed",
  textAlpha: 100,
};

const num = (value: unknown, fallback: number): number =>
  typeof value === "number" && Number.isFinite(value) ? value : fallback;

const clampPct = (value: number): number => Math.min(100, Math.max(0, value));

/** 读出已保存的外观；字段缺失或越界时逐项回落，不让一条坏数据毁掉整块界面 */
export function loadOverlayStyle(): OverlayStyle {
  try {
    const raw = getItem(OVERLAY_STYLE_KEY);
    if (raw === null) return DEFAULT_OVERLAY_STYLE;
    const parsed = JSON.parse(raw) as Partial<OverlayStyle>;
    return {
      bg: typeof parsed.bg === "string" ? parsed.bg : DEFAULT_OVERLAY_STYLE.bg,
      bgAlpha: clampPct(num(parsed.bgAlpha, DEFAULT_OVERLAY_STYLE.bgAlpha)),
      text: typeof parsed.text === "string" ? parsed.text : DEFAULT_OVERLAY_STYLE.text,
      textAlpha: clampPct(num(parsed.textAlpha, DEFAULT_OVERLAY_STYLE.textAlpha)),
    };
  } catch {
    return DEFAULT_OVERLAY_STYLE;
  }
}

export function saveOverlayStyle(style: OverlayStyle): void {
  setItem(OVERLAY_STYLE_KEY, JSON.stringify(style));
}

/** #rrggbb → "r, g, b"；非法值回落到默认背景色，避免 rgba() 失效导致面板变透明 */
function rgbTriplet(hex: string): string {
  const m = /^#?([0-9a-f]{6})$/i.exec(hex.trim());
  if (m === null) return "14, 21, 18";
  const n = parseInt(m[1], 16);
  return `${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}`;
}

/**
 * 把外观折算成悬浮窗根元素上的 CSS 变量。
 *
 * 次级文字（问题摘要、时间戳）不单独给颜色选择器，而是按正文 alpha
 * 乘以固定系数派生——用户只需调两个不透明度，层次关系始终成立。
 */
export function overlayCssVars(style: OverlayStyle): CSSProperties {
  const alpha = style.textAlpha / 100;
  const bg = rgbTriplet(style.bg);
  const fg = rgbTriplet(style.text);
  return {
    "--ov-bg": `rgba(${bg}, ${(style.bgAlpha / 100).toFixed(3)})`,
    "--ov-fg": `rgba(${fg}, ${alpha.toFixed(3)})`,
    "--ov-fg-dim": `rgba(${fg}, ${(alpha * 0.62).toFixed(3)})`,
    "--ov-fg-faint": `rgba(${fg}, ${(alpha * 0.42).toFixed(3)})`,
  } as CSSProperties;
}
