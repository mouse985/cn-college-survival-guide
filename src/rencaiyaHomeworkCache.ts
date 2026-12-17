import type { RenCaiYaHomework } from "./types";
import { getItem, setItem } from "./qqstore";

/**
 * 人才呀作业本地缓存。
 *
 * 作业列表只在「打开某门课程」时才会请求一次。用户希望在底部「未完成作业」
 * 里直接看到汇总，而不想每次进页面都重新扫一遍课程，所以把每次拉到的结果
 * 落到 localStorage，汇总页只读缓存、不发请求。
 *
 * 键按账号隔离：不同博思账号的作业不能混在一起。
 */

/** 一门课缓存的作业快照 */
export interface CachedCourse {
  courseId: string;
  courseName: string;
  /** 最近一次拉取时间（ms），仅用于界面提示 */
  at: number;
  items: RenCaiYaHomework[];
}

interface StoredCourse {
  courseName: string;
  at: number;
  items: RenCaiYaHomework[];
}

type StoredAccount = Record<string, StoredCourse>;

const PREFIX = "qingqian.rencaiya.homework.";

function storageKey(uid: string): string {
  return `${PREFIX}${uid}`;
}

function read(uid: string): StoredAccount {
  try {
    const raw = getItem(storageKey(uid));
    if (raw === null) return {};
    const parsed: unknown = JSON.parse(raw);
    if (parsed === null || typeof parsed !== "object") return {};
    return parsed as StoredAccount;
  } catch {
    // 存储被禁用或内容损坏：当作没有缓存，汇总页会提示先打开课程
    return {};
  }
}

function write(uid: string, data: StoredAccount): void {
  try {
    setItem(storageKey(uid), JSON.stringify(data));
  } catch {
    // 配额满 / 隐私模式：缓存写不进去不影响课程页本身
  }
}

/** 课程页每次拉到作业列表后调用，覆盖该课程的最新快照 */
export function saveCourseHomeworks(
  uid: string,
  courseId: string,
  courseName: string,
  items: RenCaiYaHomework[],
): void {
  const data = read(uid);
  data[courseId] = { courseName, at: Date.now(), items };
  write(uid, data);
}

/** 读取某账号已缓存的所有课程作业 */
export function listCachedHomeworks(uid: string): CachedCourse[] {
  const data = read(uid);
  return Object.entries(data)
    .map(([courseId, course]) => ({
      courseId,
      courseName: course.courseName,
      at: course.at,
      items: course.items,
    }))
    .sort((a, b) => a.courseName.localeCompare(b.courseName, "zh-CN"));
}

/**
 * 作业提交成功后从缓存里剔除，避免「未完成」页一直挂着已经交过的作业。
 *
 * 返回是否真的删掉了：调用方据此决定要不要重新读一遍缓存，
 * 避免每秒轮询都触发一次 localStorage 重写。
 */
export function removeCachedHomework(
  uid: string,
  courseId: string,
  activityId: number,
): boolean {
  const data = read(uid);
  const course = data[courseId];
  if (course === undefined) return false;
  const next = course.items.filter((item) => item.activity_id !== activityId);
  if (next.length === course.items.length) return false;
  course.items = next;
  write(uid, data);
  return true;
}

/**
 * 「可作答」的判定，与课程页、后端 is_pending_solvable 口径完全一致：
 * 进行中（state=1）+ 待完成或打回（work_status=1/4）。
 *
 * 主观作业（homework_style=1）交的是文件，平台在截止前允许覆盖重交：
 * 已完成（work_status=2）的主观作业也放进汇总，供用户重新生成并提交。
 * 已完成的客观卷不重做；已结束（state≠1）的作业无法再提交。
 */
export function canSolveHomework(homework: RenCaiYaHomework): boolean {
  if (
    (homework.homework_style !== "1" && homework.homework_style !== "2") ||
    homework.state !== "1"
  ) {
    return false;
  }
  if (homework.work_status === "1" || homework.work_status === "4") return true;
  return homework.homework_style === "1" && homework.work_status === "2";
}
