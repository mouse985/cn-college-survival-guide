import type { AnswerPace } from "./types";
import { getItem, setItem } from "./qqstore";

/**
 * 答题节奏：当前青签账号自己的设置
 *
 * 放在 localStorage 而不是后端：它只决定本机的操作间隔，
 * 换课程、换平台都沿用同一份，不需要跨设备同步；但不同青签账号各有一份。
 * 智能体配置页写入，各答题输入口读取，一次配置对所有自动答题生效。
 */
const PACE_KEY = "qingqian.answer-pace";
const DEFAULT_PACE: AnswerPace = "human";

export function loadPace(): AnswerPace {
  const raw = getItem(PACE_KEY);
  return raw === "fast" || raw === "human" ? raw : DEFAULT_PACE;
}

export function savePace(pace: AnswerPace): void {
  setItem(PACE_KEY, pace);
}
