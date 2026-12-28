import { invoke } from "@tauri-apps/api/core";

/**
 * 系统级定位能力快照。
 *
 * 官方系统级覆盖 API 属于微软 LAF：只有 MSIX/稀疏包声明 runFullTrust、
 * 且拿到解锁 token 才能用。这里如实返回每一步的状态，不把失败当成功。
 */
export interface SystemLocationReport {
  platform: string;
  windowsVersion: string;
  build: number;
  elevated: boolean;
  packaged: boolean;
  packageName: string | null;
  runFullTrust: boolean;
  packageNote: string | null;
  lafSupported: boolean;
  lafUnlocked: boolean;
  lafFeature: string;
  lafError: string | null;
  recommended: string;
  checkedAt: number;
}

/** 系统级定位能力探测：MSIX 身份 / runFullTrust / LAF 是否解锁 */
export function systemLocationProbe(): Promise<SystemLocationReport> {
  return invoke<SystemLocationReport>("system_location_probe");
}

/** 以管理员身份重新探测（UAC 提权通道） */
export function systemLocationElevateProbe(): Promise<SystemLocationReport> {
  return invoke<SystemLocationReport>("system_location_elevate_probe");
}
