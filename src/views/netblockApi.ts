import { invoke } from "@tauri-apps/api/core";

/** 禁网工具：提权状态（普通权限下只能看清单，不能改规则） */
export interface NetBlockStatus {
  platform: string;
  elevated: boolean;
}

/** 禁网清单条目：对应 Windows 防火墙里的一对 block 规则（in/out） */
export interface NetBlockEntry {
  id: string;
  name: string;
  path: string;
  /** true = 阻断中；false = 已暂停（规则保留，网络已恢复） */
  enabled: boolean;
  addedAt: number;
  /** 提权态下经 netsh 校验规则仍在防火墙里；普通权限下无法读取，为 false */
  verified: boolean;
}

/** 运行中进程（同路径多实例已合并） */
export interface NetBlockProcess {
  pid: number;
  name: string;
  /** 受保护进程读不到路径 → null（此时不能禁网） */
  path: string | null;
  /** exe 位于系统目录（%SystemRoot%） */
  system: boolean;
  instances: number;
}

/** 已安装程序（注册表 Uninstall 项解析出的主程序） */
export interface NetBlockApp {
  name: string;
  exe: string | null;
  location: string;
  publisher: string | null;
}

/** 禁网工具：提权状态 */
export function netblockStatus(): Promise<NetBlockStatus> {
  return invoke<NetBlockStatus>("netblock_status");
}

/** 禁网工具：弹系统文件框挑一个 exe */
export function netblockPickExe(): Promise<string | null> {
  return invoke<string | null>("netblock_pick_exe");
}

/** 禁网工具：运行中进程 */
export function netblockListProcesses(): Promise<NetBlockProcess[]> {
  return invoke<NetBlockProcess[]>("netblock_list_processes");
}

/** 禁网工具：已安装程序 */
export function netblockListInstalled(): Promise<NetBlockApp[]> {
  return invoke<NetBlockApp[]>("netblock_list_installed");
}

/** 禁网工具：已禁网清单 */
export function netblockRules(): Promise<NetBlockEntry[]> {
  return invoke<NetBlockEntry[]>("netblock_rules");
}

/** 禁网工具：禁网一个 exe（写 in/out 两条 block 规则） */
export function netblockAdd(path: string, name?: string): Promise<NetBlockEntry> {
  return invoke<NetBlockEntry>("netblock_add", { path, name: name ?? null });
}

/** 禁网工具：热开关（暂停 / 恢复，瞬时生效） */
export function netblockToggle(id: string, enabled: boolean): Promise<void> {
  return invoke("netblock_toggle", { id, enabled });
}

/** 禁网工具：移除禁网（删除两条规则，联网完全恢复） */
export function netblockRemove(id: string): Promise<void> {
  return invoke("netblock_remove", { id });
}

/** 禁网工具：以管理员身份重启应用 */
export function netblockRelaunchElevated(): Promise<void> {
  return invoke("netblock_relaunch_elevated");
}
