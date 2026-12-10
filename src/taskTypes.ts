import type { Activity } from "./types";

/**
 * 任务分类：任务分栏里与「作业 / 考试」「问卷」同级的一级入口。
 *
 * 一个分类可以对应多个 activeType——学习通在不同入口/版本下对同一类活动
 * 会下发不同的类型号，按语义合并比按数字拆卡更符合用户认知。
 */
export interface TaskCategory {
  label: string;
  /** 入口卡左侧的图标字（取分类名首字，不引入图标库） */
  icon: string;
  /** 归属的 activeType；所在数组顺序决定入口卡排序 */
  types: number[];
  /** 分类页顶部的说明：这一页能做什么、不能做什么 */
  hint: string;
  /** 有专门分支页的分类；null 表示通用只读列表 */
  page: "work" | "survey" | "quiz" | null;
}

/** 分组后的分类：入口卡与分类页共用 */
export interface TaskGroup extends Omit<TaskCategory, "types"> {
  types: number[];
  activities: Activity[];
  /** 进行中的条数（status=1），入口卡直接显示 */
  liveCount: number;
}

/**
 * activeType → 分类。
 *
 * 19 / 14 是本项目实测确认过的（作业 / 考试伪活动、问卷）；其余取自学习通
 * `ActiveType` 枚举（抢答 4、主题讨论 5、选人 11、直播 17、评分 23、分组任务 35、
 * PPT 课堂 40、随堂练习 42、投票 43、通知 45、学生反馈 46、计时器 47、白板 49、
 * 同步课堂 51、定时签到 54、超星课堂 56、抽签 59、打卡 61、腾讯会议 64、
 * 互动练习 68、签退 74、群聊签到 75、AI 实践 77）。
 *
 * 这些类型只做“入口与提醒”，不猜测未公开的提交接口；
 * 表里没有的 activeType 也不会被丢掉，统一落到“其他活动（类型 N）”，
 * 保证任务列表不因枚举不全而静默少一块。
 */
const TASK_CATEGORIES: TaskCategory[] = [
  {
    label: "作业 / 考试",
    icon: "作",
    types: [19],
    hint: "点进去扫描作业列表；客观题可 AI 作答并提交。",
    page: "work",
  },
  {
    label: "问卷",
    icon: "卷",
    types: [14],
    hint: "点进去逐份判定提交状态；可自动作答。",
    page: "survey",
  },
  {
    label: "抢答",
    icon: "抢",
    types: [4],
    hint: "抢答需要在学习通内参与，本页只做提醒。",
    page: null,
  },
  {
    label: "主题讨论",
    icon: "讨",
    types: [5],
    hint: "主题讨论需要在学习通的课程讨论区参与。",
    page: null,
  },
  {
    label: "选人",
    icon: "选",
    types: [11],
    hint: "老师点选后需要本人响应，本页只做提醒。",
    page: null,
  },
  {
    label: "直播",
    icon: "播",
    types: [17],
    hint: "直播需要在学习通内进入直播间观看。",
    page: null,
  },
  {
    label: "评分",
    icon: "分",
    types: [23],
    hint: "评分需要在学习通课堂内完成。",
    page: null,
  },
  {
    label: "分组任务",
    icon: "组",
    types: [35],
    hint: "分组任务需要按小组在学习通内提交。",
    page: null,
  },
  {
    label: "PPT 课堂",
    icon: "P",
    types: [40],
    hint: "PPT 课堂需要在学习通内进入课堂参与。",
    page: null,
  },
  {
    label: "随堂练习",
    icon: "练",
    types: [42],
    hint: "点进去可让 AI 逐题作答并自动提交；提交不可撤销。",
    page: "quiz",
  },
  {
    label: "投票",
    icon: "投",
    types: [43],
    hint: "投票需要在学习通课堂内参与。",
    page: null,
  },
  {
    label: "通知",
    icon: "通",
    types: [45],
    hint: "通知只读，内容以学习通内的公告为准。",
    page: null,
  },
  {
    label: "学生反馈",
    icon: "馈",
    types: [46],
    hint: "学生反馈需要在学习通内提交。",
    page: null,
  },
  {
    label: "计时器",
    icon: "时",
    types: [47],
    hint: "计时器由老师控制，本页只做展示。",
    page: null,
  },
  {
    label: "白板",
    icon: "板",
    types: [49],
    hint: "白板需要在学习通课堂内查看或书写。",
    page: null,
  },
  {
    label: "同步课堂",
    icon: "同",
    types: [51],
    hint: "同步课堂需要在学习通内进入。",
    page: null,
  },
  {
    label: "定时签到",
    icon: "定",
    types: [54],
    hint: "定时签到到点后在学习通内完成。",
    page: null,
  },
  {
    label: "超星课堂",
    icon: "课",
    types: [56],
    hint: "超星课堂需要在学习通内进入。",
    page: null,
  },
  {
    label: "抽签",
    icon: "签",
    types: [59],
    hint: "抽签由老师发起，本页只做提醒。",
    page: null,
  },
  {
    label: "打卡",
    icon: "卡",
    types: [61],
    hint: "打卡需要在学习通内完成。",
    page: null,
  },
  {
    label: "腾讯会议",
    icon: "会",
    types: [64],
    hint: "腾讯会议需要按老师给的会议入口进入。",
    page: null,
  },
  {
    label: "互动练习",
    icon: "互",
    types: [68],
    hint: "互动练习需要在课堂内限时作答。",
    page: null,
  },
  {
    label: "签退",
    icon: "退",
    types: [74],
    hint: "签退需要在学习通内完成。",
    page: null,
  },
  {
    label: "群聊签到",
    icon: "群",
    types: [75],
    hint: "群聊签到需要在学习通群聊内完成。",
    page: null,
  },
  {
    label: "AI 实践",
    icon: "AI",
    types: [77],
    hint: "AI 实践需要在学习通内完成。",
    page: null,
  },
];

const CATEGORY_BY_TYPE = new Map<number, TaskCategory>();
for (const category of TASK_CATEGORIES) {
  for (const type of category.types) CATEGORY_BY_TYPE.set(type, category);
}

/**
 * 把一次课程扫描带下来的非签到活动按分类分组。
 *
 * 不发任何请求：数据就是 `CourseScan.tasks` 那一份，分组只做内存归类。
 * 空分类不进入结果，任务分栏不会出现“共 0 项”的入口。
 */
export function groupTasks(tasks: Activity[]): TaskGroup[] {
  const known = new Map<TaskCategory, Activity[]>();
  const unknown = new Map<number, Activity[]>();

  for (const act of tasks) {
    const category = CATEGORY_BY_TYPE.get(act.active_type);
    if (category === undefined) {
      const list = unknown.get(act.active_type) ?? [];
      list.push(act);
      unknown.set(act.active_type, list);
      continue;
    }
    const list = known.get(category) ?? [];
    list.push(act);
    known.set(category, list);
  }

  const groups: TaskGroup[] = [];
  for (const category of TASK_CATEGORIES) {
    // 作业/考试、问卷是固定入口：即使这门课暂时没有对应活动也要能点进去，
    // 否则「本课程暂无任务」会把扫描作业的入口一起藏掉。
    // 随堂练习没有独立扫描入口，没有活动时就不占一个空卡片。
    const alwaysShow = category.page === "work" || category.page === "survey";
    const activities = known.get(category) ?? [];
    if (activities.length === 0 && !alwaysShow) continue;
    activities.sort((a, b) => b.start_time - a.start_time);
    groups.push({
      ...category,
      activities,
      liveCount: activities.filter((a) => a.status === 1).length,
    });
  }

  // 未知类型按类型号稳定排序，避免每次扫描入口卡顺序跳动
  for (const [type, activities] of [...unknown.entries()].sort((a, b) => a[0] - b[0])) {
    activities.sort((a, b) => b.start_time - a.start_time);
    groups.push({
      label: `其他活动（类型 ${type}）`,
      icon: "其",
      types: [type],
      hint: "该类型还没有代操作接口，本页只展示活动信息，请在学习通内完成。",
      page: null,
      activities,
      liveCount: activities.filter((a) => a.status === 1).length,
    });
  }

  return groups;
}
