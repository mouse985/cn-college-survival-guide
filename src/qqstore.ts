/**
 * 本地存储的账号前缀
 *
 * 前端 localStorage 是整个软件共用的一份（所有账号、所有窗口同源）。账号数据
 * 必须按青签账号分开，否则换个账号登录会看到上一个账号的界面状态。
 *
 * 当前账号编号记在 `qq.current`：主窗口登录/退出时写入，悬浮窗等独立窗口读
 * 同一个键拿到同一个前缀——它们和主窗口同源，读得到。
 *
 * 未登录时统一用 `qq.guest.` 前缀：这种状态下不允许产生需要长期保留的账号数据，
 * 写进去的也只是本次会话的临时界面状态。
 */

const CURRENT_KEY = "qq.current";

/** 登录/退出时调用；`null` 表示未登录 */
export function setCurrentAccount(id: number | null): void {
  if (id === null) {
    localStorage.removeItem(CURRENT_KEY);
    return;
  }
  localStorage.setItem(CURRENT_KEY, String(id));
}

function prefix(): string {
  const id = localStorage.getItem(CURRENT_KEY);
  return id ? `qq.${id}.` : "qq.guest.";
}

export function getItem(key: string): string | null {
  return localStorage.getItem(prefix() + key);
}

export function setItem(key: string, value: string): void {
  localStorage.setItem(prefix() + key, value);
}

export function removeItem(key: string): void {
  localStorage.removeItem(prefix() + key);
}
