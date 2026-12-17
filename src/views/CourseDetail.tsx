import { useEffect, useState } from "react";
import type {
  Course,
  CourseScan,
  GestureActivity,
  LocationActivity,
  Platform,
  RenCaiYaCourse,
  RenCaiYaCourseDetail,
  RenCaiYaHomework,
  RenCaiYaHomeworkQueueSnapshot,
  SignCourseContext,
} from "../types";
import {
  getRenCaiYaCourseDetail,
  getRenCaiYaHomeworks,
  getRenCaiYaSignCode,
  listRenCaiYaHomeworkQueues,
  scanCourse,
  signRenCaiYaRollCall,
  startRenCaiYaHomeworkQueue,
  stopRenCaiYaHomeworkQueue,
} from "../api";
import { confirmDialog } from "../dialog";
import AnswerPad from "./AnswerPad";
import StudyPad from "./StudyPad";
import SignDetailPage from "./SignDetailPage";
import SurveyPage from "./SurveyPage";
import WorkPage from "./WorkPage";
import ExamEntryPage from "./ExamEntryPage";
import ActivityListPage from "./ActivityListPage";
import QuizPage from "./QuizPage";
import { canSolveHomework, saveCourseHomeworks } from "../rencaiyaHomeworkCache";
import { groupTasks, type TaskGroup } from "../taskTypes";

interface Props {
  platform: Platform;
  uid: string;
  course: Course | RenCaiYaCourse;
  onBack: () => void;
  /**
   * 把本课程 + 本次扫描结果交给签到台。
   *
   * 只有学习通课程有：签到台据此把扫描范围锁在本课程，并直接铺开 `scan`，
   * 不再对同一门课重新打一遍接口。
   */
  onOpenSignDesk?: (ctx: SignCourseContext) => void;
}

type Tab = "sign" | "task" | "homework" | "study" | "answer";
type Tone = "live" | "end" | "ok" | "warn";

/** 归一化后的一行活动/任务，博思两栏共用同一套渲染 */
interface EventItem {
  key: string;
  title: string;
  sub: string;
  tag: string;
  tone: Tone;
  /** 博思签到活动的 activityId，用来拉四位签到码 */
  activityId?: number;
}

/** 学习通课程内的子页：签到详情 / 作业考试 / 考试直达 / 问卷 / 通用任务分类 */
type SubPage =
  | { name: "sign"; activity: LocationActivity | GestureActivity }
  | { name: "work" }
  | { name: "examEntry" }
  | { name: "survey" }
  | { name: "quiz"; group: TaskGroup }
  | { name: "activity"; group: TaskGroup };

/** 课程详情：签到活动 / 任务 两个分栏 */
export default function CourseDetail({ platform, uid, course, onBack, onOpenSignDesk }: Props) {
  const [tab, setTab] = useState<Tab>("sign");
  // 学习通：一次单课程扫描同时供签到分栏与任务分栏使用
  const [courseScan, setCourseScan] = useState<CourseScan | null>(null);
  const [scanning, setScanning] = useState(false);
  /** 本次扫描完成时刻：页头显示「本次扫描 hh:mm」，不暗示会自动刷新 */
  const [scannedAt, setScannedAt] = useState<number | null>(null);
  // 博思走课程详情接口，一个响应直接返回两栏数据
  const [rencaiya, setRencaiya] = useState<RenCaiYaCourseDetail | null>(null);
  const [error, setError] = useState<string | null>(null);
  /** 子页整体替换渲染；返回键回到 null */
  const [subPage, setSubPage] = useState<SubPage | null>(null);
  // 签到码弹窗：value 为 null 表示正在请求
  const [code, setCode] = useState<{ title: string; value: string | null } | null>(null);
  const [codeLoading, setCodeLoading] = useState<number | null>(null);
  /** 一键代签：正在上报的 activityId，以及成功提示 */
  const [signingId, setSigningId] = useState<number | null>(null);
  const [signNotice, setSignNotice] = useState<string | null>(null);
  // 作业列表与 AI 解答队列（仅博思）
  const [homeworks, setHomeworks] = useState<RenCaiYaHomework[] | null>(null);
  const [homeworkError, setHomeworkError] = useState<string | null>(null);
  const [startingId, setStartingId] = useState<number | null>(null);
  const [homeworkQueue, setHomeworkQueue] =
    useState<RenCaiYaHomeworkQueueSnapshot | null>(null);
  const [showResult, setShowResult] = useState(false);

  const courseKey =
    platform === "chaoxing"
      ? `${(course as Course).course_id}-${(course as Course).class_id}`
      : (course as RenCaiYaCourse).id;

  /** 学习通：只扫这一门课，签到与任务共用同一次活动列表响应 */
  const loadScan = async (force = false) => {
    setScanning(true);
    setError(null);
    try {
      const scan = await scanCourse(uid, course as Course, force);
      setCourseScan(scan);
      setScannedAt(Date.now());
    } catch (e) {
      // 整门课失败（含限流）保留上一次结果，只提示错误，
      // 不能清空让人误以为「这门课没有签到」
      setError(`扫描失败：${String(e)}`);
    } finally {
      setScanning(false);
    }
  };

  useEffect(() => {
    // 换课程/账号后上一次的代签提示不再适用
    setSignNotice(null);
    (async () => {
      try {
        if (platform === "chaoxing") {
          await loadScan();
        } else {
          setRencaiya(await getRenCaiYaCourseDetail(uid, (course as RenCaiYaCourse).id));
        }
      } catch (e) {
        setError(String(e));
      }
    })();
    // courseKey 已覆盖课程切换；扫描只在进入课程时发生一次
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [platform, uid, courseKey]);

  // 作业列表独立加载：作业接口失败不应该把签到/任务一起变成错误页
  useEffect(() => {
    if (platform !== "rencaiya") return;
    let alive = true;
    setHomeworks(null);
    setHomeworkError(null);
    setHomeworkQueue(null);
    getRenCaiYaHomeworks(uid, (course as RenCaiYaCourse).id)
      .then((list) => {
        if (!alive) return;
        setHomeworks(list);
        // 汇总页（底部「未完成作业」）只读缓存，这里负责把最新结果写进去
        saveCourseHomeworks(uid, (course as RenCaiYaCourse).id, course.name, list);
      })
      .catch((e) => {
        if (!alive) return;
        setHomeworkError(String(e));
        setHomeworks([]);
      });
    return () => {
      alive = false;
    };
    // courseKey 已覆盖课程切换
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [platform, uid, courseKey]);

  // 作业队列快照：`:core` 每秒发布一次，作业分栏可见时轮询
  useEffect(() => {
    if (platform !== "rencaiya" || tab !== "homework") return;
    let alive = true;
    const tick = async () => {
      try {
        const courseId = (course as RenCaiYaCourse).id;
        const list = await listRenCaiYaHomeworkQueues();
        const mine = list.find((q) => q.uid === uid && q.course_id === courseId);
        if (alive && mine !== undefined) setHomeworkQueue(mine);
      } catch {
        // 悬浮/轮询失败不打扰用户，下一轮会重试
      }
    };
    void tick();
    const timer = window.setInterval(() => void tick(), 1000);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
    // courseKey 已覆盖课程切换
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [platform, uid, courseKey, tab]);

  // 提交完成后刷新作业列表：把「待完成」更新成「已完成」
  useEffect(() => {
    if (platform !== "rencaiya" || homeworkQueue?.submitted !== true) return;
    let alive = true;
    getRenCaiYaHomeworks(uid, (course as RenCaiYaCourse).id)
      .then((list) => {
        if (!alive) return;
        setHomeworks(list);
        // 提交后状态变了（待完成 → 已完成），同步刷新汇总页的缓存
        saveCourseHomeworks(uid, (course as RenCaiYaCourse).id, course.name, list);
      })
      .catch(() => {
        // 列表刷新失败不影响结果展示，下次进入页面会重新拉
      });
    return () => {
      alive = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [platform, uid, courseKey, homeworkQueue?.submitted]);

  // 刷课页与答题页自己管数据，不参与活动/任务的加载态
  const listTab = tab === "sign" || tab === "task";
  const loading =
    !listTab ? false : platform === "chaoxing" ? courseScan === null : rencaiya === null;

  /** 拉取某次签到活动的四位签到码，结果放进弹窗 */
  const fetchSignCode = async (activityId: number, title: string) => {
    setError(null);
    setCodeLoading(activityId);
    setCode({ title, value: null });
    try {
      const value = await getRenCaiYaSignCode(uid, courseKey, activityId);
      setCode({ title, value });
    } catch (e) {
      setError(String(e));
      setCode(null);
    } finally {
      setCodeLoading(null);
    }
  };

  /**
   * 一键代签：取到四位签到码后立即上报
   *
   * 省掉「看码 → 回平台 → 输码」的手动环节。签到成功后刷新课程详情，
   * 让列表状态跟着变成「已签到」；刷新失败不影响签到结果本身。
   */
  const oneClickSign = async (activityId: number, title: string) => {
    setError(null);
    setSignNotice(null);
    setSigningId(activityId);
    try {
      const value = await signRenCaiYaRollCall(uid, courseKey, activityId);
      setSignNotice(`「${title}」已上报签到码 ${value}，签到成功`);
      try {
        setRencaiya(await getRenCaiYaCourseDetail(uid, (course as RenCaiYaCourse).id));
      } catch {
        // 签到已经成功，列表刷新失败不改变结果；下次进课程会重新拉
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setSigningId(null);
    }
  };

  /**
   * AI 答题并提交
   *
   * 队列跑在 `:core`：取卷、逐题解答、提交都在那边完成，主进程被划掉也会继续。
   * 提交不可撤销，所以先用 confirm 明确告知。
   */
  const solveHomework = async (hw: RenCaiYaHomework) => {
    const labels = ["待完成", "已完成", "未完成", "打回"];
    const status = labels[Number(hw.work_status) - 1] ?? "未知";
    // 主观作业已完成也允许重交：平台会覆盖上一次提交的附件
    const resubmit = hw.homework_style === "1" && hw.work_status === "2";
    const tip = resubmit
      ? `将对「${hw.name}」（${status}）重新生成并提交，会覆盖上次提交。`
      : `将对「${hw.name}」（${status}）执行 AI 答题并提交，提交后不可修改。`;
    const ok = await confirmDialog({ title: "AI 作答提交", message: tip, confirmText: "继续" });
    if (!ok) {
      return;
    }
    setHomeworkError(null);
    setStartingId(hw.activity_id);
    try {
      const snapshot = await startRenCaiYaHomeworkQueue(
        uid,
        (course as RenCaiYaCourse).id,
        course.name,
        hw.activity_id,
      );
      setHomeworkQueue(snapshot);
    } catch (e) {
      setHomeworkError(String(e));
    } finally {
      setStartingId(null);
    }
  };

  /** 停止当前作业队列：worker 在题目之间收尾，不会提交半份卷子 */
  const stopHomework = async () => {
    if (homeworkQueue === null) return;
    try {
      const next = await stopRenCaiYaHomeworkQueue(uid, homeworkQueue.activity_id);
      if (next !== null) setHomeworkQueue(next);
    } catch (e) {
      setHomeworkError(String(e));
    }
  };

  /** 已结束的队列直接看结果；失败则允许重新跑一遍 */
  const handleHomeworkClick = (hw: RenCaiYaHomework) => {
    const q = homeworkQueue?.activity_id === hw.activity_id ? homeworkQueue : null;
    if (q !== null && q.finished && q.status !== "failed") {
      setShowResult(true);
      return;
    }
    void solveHomework(hw);
  };

  /** 作业状态文案（与网页端 workStatus 口径一致） */
  const homeworkLabel = (w: RenCaiYaHomework): string =>
    ({ "1": "待完成", "2": "已完成", "3": "未完成", "4": "打回" })[w.work_status] ?? "未知";

  /** 可自动作答口径与后端 is_pending_solvable 一致（含可重交的已完成主观作业） */

  const homeworksTone = (w: RenCaiYaHomework): Tone => {
    if (w.work_status === "2") return "ok";
    if (w.work_status === "3") return "end";
    return "warn";
  };

  /** 博思签到列表：一个详情响应直接给出，不需要再扫描 */
  const rencaiyaSignItems: EventItem[] = (rencaiya?.activities ?? []).map((a) => {
    const live = a.status === "1";
    return {
      key: `s-${a.id}`,
      title: a.name || "签到活动",
      sub:
        a.sign_time !== null
          ? `${a.start_time} ~ ${a.end_time} · 签到于 ${a.sign_time}`
          : `${a.start_time} ~ ${a.end_time}`,
      tag: a.signed ? "已签到" : live ? "未签到" : "已结束",
      tone: a.signed ? ("ok" as Tone) : live ? ("warn" as Tone) : ("end" as Tone),
      activityId: a.id,
    };
  });

  /** 博思课程认证列表（课程详情「任务」分栏） */
  const rencaiyaTaskItems: EventItem[] = (rencaiya?.tasks ?? []).map((t) => {
    const detail = [t.introduction.trim()];
    if (t.max_score !== null) detail.push(`最高分 ${t.max_score} 分`);
    return {
      key: `t-${t.id}`,
      title: t.name || "课程认证",
      sub: detail.filter(Boolean).join(" · ") || "—",
      tag: t.passed ? "认证通过" : t.joined ? "认证未通过" : "未认证",
      tone: t.passed ? ("ok" as Tone) : t.joined ? ("warn" as Tone) : ("end" as Tone),
    };
  });

  /**
   * 学习通签到卡
   *
   * locations/gestures 只装「进行中且未签到」，已签到 / 已结束的标题与时间
   * 只有 sign_acts 里有，所以三组状态都用这一份原始列表拼。
   */
  const signCards = (() => {
    if (courseScan === null) return [];
    const signed = new Set(courseScan.signed_ids);
    const locById = new Map(courseScan.locations.map((l) => [l.active_id, l]));
    const gestById = new Map(courseScan.gestures.map((g) => [g.active_id, g]));
    const codeById = new Map(courseScan.codes.map((c) => [c.active_id, c]));
    return courseScan.sign_acts
      .map((a) => {
        const loc = locById.get(a.id) ?? null;
        const gest = gestById.get(a.id) ?? null;
        const code = codeById.get(a.id) ?? null;
        const isSigned = signed.has(a.id);
        const live = a.status === 1;
        return {
          act: a,
          loc,
          gest,
          code,
          isSigned,
          live,
          /** 进行中、未签到、且扫描到了详情，才允许进签到页 */
          enterable: live && !isSigned && (loc !== null || gest !== null),
          typeLabel:
            loc !== null
              ? "位置签到"
              : gest !== null
                ? "手势签到"
                : code !== null
                  ? "签到码签到"
                  : "其它签到",
          detail:
            loc !== null
              ? `${loc.address || loc.label || "教师位置"} · ±${Math.round(loc.accuracy)} 米`
              : gest !== null
                ? `手势编码 ${gest.sign_code}`
                : code !== null
                  ? code.sign_code
                    ? "签到码见下方"
                    : "签到码暂未取到"
                  : a.name_two,
          tone: isSigned ? ("ok" as Tone) : live ? ("live" as Tone) : ("end" as Tone),
          tag: isSigned ? "已签到" : live ? "进行中" : "已结束",
        };
      })
      .sort((x, y) => y.act.start_time - x.act.start_time);
  })();

  const liveSignCards = signCards.filter((c) => c.live && !c.isSigned);
  const doneSignCards = signCards.filter((c) => !c.live || c.isSigned);

  /**
   * 学习通任务分栏：按 activeType 分组出所有一级入口
   *
   * 分组只做内存归类，数据仍来自进入课程时那一次活动列表，不额外发请求。
   * 作业/考试、问卷走各自的分支页；其余类型（抢答、讨论、直播……）走通用只读页。
   */
  const taskGroups = groupTasks(courseScan?.tasks ?? []);
  const surveyActs = taskGroups.find((g) => g.page === "survey")?.activities ?? [];

  const signCount = platform === "chaoxing" ? signCards.length : rencaiyaSignItems.length;
  const taskCount =
    platform === "chaoxing" ? (courseScan?.tasks.length ?? 0) : rencaiyaTaskItems.length;
  /** 博思两栏共用一套行渲染；学习通在下面单独渲染 */
  const items =
    platform === "rencaiya"
      ? tab === "sign"
        ? rencaiyaSignItems
        : rencaiyaTaskItems
      : [];

  /** 学习通签到卡：只有拿到详情、进行中且未签到的活动能点进签到页 */
  const renderSignCard = (card: (typeof signCards)[number]) => {
    const done = card.isSigned || !card.live;
    return (
      <div
        className="activity-row"
        key={card.act.id}
        style={done ? { opacity: 0.68 } : undefined}
      >
        <div className="activity-head">
          <span className="event-title">
            {card.typeLabel} · {card.act.name_one || card.act.name_two || "签到活动"}
          </span>
          <span className={`status-pill pill-${card.tone}`}>{card.tag}</span>
        </div>
        <p className="activity-sub">
          <span>{card.detail}</span>
          <span>{clock(card.act.start_time)}</span>
        </p>
        {card.code !== null && card.code.sign_code !== "" && (
          <>
            <div className="sign-code-inline">{card.code.sign_code}</div>
            <p className="sign-code-note">回学习通输入上面的数字完成签到</p>
          </>
        )}
        {card.enterable && (
          <div className="activity-actions">
            <button
              className="btn-mini"
              onClick={() => {
                if (card.loc !== null) {
                  setSubPage({ name: "sign", activity: card.loc });
                } else if (card.gest !== null) {
                  setSubPage({ name: "sign", activity: card.gest });
                }
              }}
            >
              {card.loc !== null ? "位置签到 · 去处理" : "查看手势"}
            </button>
          </div>
        )}
        {!card.enterable && card.live && !card.isSigned && card.code === null && (
          <p className="activity-sub">
            <span>这类签到没有可注入的详情，请在学习通内完成</span>
          </p>
        )}
      </div>
    );
  };

  const subtitle =
    platform === "chaoxing"
      ? (course as Course).teacher
      : [(course as RenCaiYaCourse).semester, (course as RenCaiYaCourse).teacher]
          .filter((s) => s !== "")
          .join(" · ");

  // 子页整块替换渲染：返回后本页的扫描结果原样保留，不重新请求
  if (subPage !== null) {
    if (subPage.name === "sign") {
      return (
        <SignDetailPage
          uid={uid}
          courseName={course.name}
          activity={subPage.activity}
          onBack={() => setSubPage(null)}
        />
      );
    }
    if (subPage.name === "work") {
      return <WorkPage uid={uid} course={course as Course} onBack={() => setSubPage(null)} />;
    }
    if (subPage.name === "examEntry") {
      return <ExamEntryPage uid={uid} course={course as Course} onBack={() => setSubPage(null)} />;
    }
    if (subPage.name === "survey") {
      return (
        <SurveyPage
          uid={uid}
          courseName={course.name}
          surveys={surveyActs}
          onBack={() => setSubPage(null)}
        />
      );
    }

    if (subPage.name === "quiz") {
      return (
        <QuizPage
          uid={uid}
          course={course as Course}
          activities={subPage.group.activities}
          onBack={() => setSubPage(null)}
        />
      );
    }
    return (
      <ActivityListPage
        icon={subPage.group.icon}
        label={subPage.group.label}
        courseName={course.name}
        hint={subPage.group.hint}
        activities={subPage.group.activities}
        onBack={() => setSubPage(null)}
      />
    );
  }

  return (
    <div className="page">
      <header className="page-head">
        <button className="icon-btn" onClick={onBack} aria-label="返回课程列表">
          ‹
        </button>
        <div className="detail-title">
          <h1 className="logo logo-sm">{course.name}</h1>
          <p className="tagline">{subtitle}</p>
        </div>
      </header>

      {error !== null && <div className="banner banner-error">{error}</div>}
      {signNotice !== null && (
        <div className="banner banner-ok">
          <span>{signNotice}</span>
          <button className="link" onClick={() => setSignNotice(null)}>
            知道了
          </button>
        </div>
      )}

      <div className="course-tabs">
        <button
          className={`course-tab${tab === "sign" ? " on" : ""}`}
          onClick={() => setTab("sign")}
        >
          签到活动
          <span className="tab-count">{signCount}</span>
        </button>
        <button
          className={`course-tab${tab === "task" ? " on" : ""}`}
          onClick={() => setTab("task")}
        >
          任务
          <span className="tab-count">{taskCount}</span>
        </button>
        {platform === "rencaiya" && (
          <button
            className={`course-tab${tab === "homework" ? " on" : ""}`}
            onClick={() => setTab("homework")}
          >
            作业
            {homeworks !== null && <span className="tab-count">{homeworks.length}</span>}
          </button>
        )}
        {platform === "chaoxing" && (
          <button
            className={`course-tab${tab === "study" ? " on" : ""}`}
            onClick={() => setTab("study")}
          >
            刷课
          </button>
        )}
        {platform === "chaoxing" && (
          <button
            className={`course-tab${tab === "answer" ? " on" : ""}`}
            onClick={() => setTab("answer")}
          >
            答题
          </button>
        )}
      </div>

      {platform === "chaoxing" && tab === "task" && (
        // 任务分栏只做分类入口：本页不发任何请求，
        // 数据来自进入课程时那一次活动列表；扫描与作答都在各自子页里显式触发。
        <div className="activity-panel">
          {taskGroups.map((group) => (
            <button
              className="activity-row entry-row"
              key={group.label}
              onClick={() => {
                if (group.page === "work") {
                  setSubPage({ name: "work" });
                } else if (group.page === "survey") {
                  setSubPage({ name: "survey" });
                } else if (group.page === "quiz") {
                  setSubPage({ name: "quiz", group });
                } else {
                  setSubPage({ name: "activity", group });
                }
              }}
            >
              <div className="activity-head">
                <span className="event-title">
                  {group.icon} · {group.label}
                </span>
                <span className="entry-go">›</span>
              </div>
              <p className="activity-sub">
                <span>
                  共 {group.activities.length} {group.page === "survey" ? "份" : "项"}
                </span>
                <span>
                  {group.page === "work"
                    ? "点进去后扫描"
                    : group.page === "survey"
                      ? "状态待判定"
                      : group.page === "quiz"
                        ? "可 AI 作答"
                        : group.liveCount > 0
                          ? `${group.liveCount} 项进行中`
                          : "暂无进行中"}
                </span>
              </p>
            </button>
          ))}

          {/* 入口 7：考试直达。独立一行，因为它不属于某个活动分类——
              它做的是「把考试直接顶到答题页」，作答仍走上面那条通用识别链路。 */}
          <button
            className="activity-row entry-row"
            onClick={() => setSubPage({ name: "examEntry" })}
          >
            <div className="activity-head">
              <span className="event-title">🎯 · 考试直达</span>
              <span className="entry-go">›</span>
            </div>
            <p className="activity-sub">
              <span>跳过找卷，直接进答题页</span>
              <span>进去点页内小圆点作答</span>
            </p>
          </button>
        </div>
      )}

      {tab === "study" && platform === "chaoxing" && (
        <StudyPad uid={uid} course={course as Course} />
      )}

      {tab === "answer" && platform === "chaoxing" && (
        <AnswerPad uid={uid} course={course as Course} />
      )}

      {tab === "homework" && platform === "rencaiya" && (
        <>
          {homeworkError !== null && <div className="banner banner-error">{homeworkError}</div>}

          {homeworks === null && homeworkError === null && (
            <div className="empty">
              <div className="spinner" />
              <p>正在加载作业…</p>
            </div>
          )}

          {homeworks !== null && homeworks.length === 0 && (
            <div className="empty">
              <p className="big-dot">◎</p>
              <p>暂无作业</p>
            </div>
          )}

          {homeworks !== null && homeworks.length > 0 && (
            <div className="activity-panel">
              {homeworks.map((hw) => {
                const q = homeworkQueue?.activity_id === hw.activity_id ? homeworkQueue : null;
                const busy = startingId === hw.activity_id || q?.running === true;
                const label = busy
                  ? "答题中…"
                  : q?.finished === true
                    ? q.status === "failed"
                      ? "重试"
                      : "查看结果"
                    : canSolveHomework(hw)
                      ? hw.homework_style === "1"
                        ? "AI 生成并提交"
                        : "AI 答题并提交"
                      : "不可作答";
                const progress =
                  q === null
                    ? null
                    : q.status === "done"
                      ? "已提交"
                      : q.status === "failed"
                        ? `失败：${q.error ?? "未知原因"}`
                        : q.status === "stopped"
                          ? "已停止（未提交）"
                          : // 主观作业没有题目数，用阶段文案代替进度
                            hw.homework_style === "1"
                            ? q.stage || "准备中"
                            : `已答 ${q.answered}/${q.total || "?"} 题`;
                return (
                  <div className="activity-row" key={hw.activity_id}>
                    <div className="activity-head">
                      <span className="event-title">{hw.name}</span>
                      <span className={`status-pill pill-${homeworksTone(hw)}`}>
                        {homeworkLabel(hw)}
                      </span>
                    </div>
                    <p className="activity-sub">
                      {hw.start_time} ~ {hw.end_time}
                      {hw.score !== null ? ` · 得分 ${hw.score}` : ""}
                    </p>
                    <p className="activity-sub">
                      {hw.homework_style === "1" ? "主观作业" : "客观作业"}
                      {progress !== null ? ` · ${progress}` : ""}
                    </p>
                    <div className="activity-actions">
                      {q?.running === true && (
                        <button className="btn-mini" onClick={() => void stopHomework()}>
                          停止
                        </button>
                      )}
                      <button
                        className="btn-mini"
                        disabled={
                          busy ||
                          ((q === null || !q.finished) && !canSolveHomework(hw))
                        }
                        onClick={() => handleHomeworkClick(hw)}
                      >
                        {label}
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </>
      )}

      {/* ---------- 学习通 · 签到活动 ---------- */}
      {platform === "chaoxing" && tab === "sign" && (
        <>
          {/* 把本课程直接交给签到台：带上已扫好的结果，跳过去不用再扫一遍。
              签到台的扫描范围也随之锁在本课程，直发不会串到别的课。 */}
          {courseScan !== null && onOpenSignDesk !== undefined && (
            <button
              className="activity-row entry-row"
              onClick={() =>
                onOpenSignDesk({ course: course as Course, scan: courseScan })
              }
            >
              <div className="activity-head">
                <span className="event-title">签到台 · 本课程</span>
                <span className="entry-go">›</span>
              </div>
              <p className="activity-sub">
                <span>带上本课程 {liveSignCards.length} 项进行中签到</span>
                <span>免重新扫描</span>
              </p>
            </button>
          )}

          {courseScan !== null && courseScan.failures.length > 0 && (
            <div className="banner banner-warn">
              <div>
                <div>有 {courseScan.failures.length} 个活动没取到详情，其余结果照常显示</div>
                <ul className="fail-list">
                  {courseScan.failures.slice(0, 5).map((line) => (
                    <li key={line}>{line}</li>
                  ))}
                </ul>
              </div>
            </div>
          )}

          {loading && scanning && (
            <div className="empty">
              <div className="spinner" />
              <p>正在扫描本课程签到…</p>
            </div>
          )}

          {loading && !scanning && (
            <div className="empty">
              <p className="big-dot">◎</p>
              <p>本课程还没扫描成功</p>
              <button className="btn-mini" onClick={() => void loadScan(true)}>
                重新扫描
              </button>
            </div>
          )}

          {!loading && signCards.length === 0 && (
            <div className="empty">
              <p className="big-dot">◎</p>
              <p>本课程暂无签到活动</p>
            </div>
          )}

          {!loading && liveSignCards.length > 0 && (
            <>
              <div className="sec-head">
                <h2 className="section-title">
                  正在签到<span className="sec-num">{liveSignCards.length}</span>
                </h2>
                <span className="sec-side">
                  {scanning ? (
                    "扫描中…"
                  ) : (
                    <>
                      {scannedAt === null ? "" : `本次扫描 ${clock(scannedAt)} · `}
                      <button
                        className="link"
                        onClick={() => void loadScan(true)}
                        disabled={scanning}
                      >
                        重新扫描
                      </button>
                    </>
                  )}
                </span>
              </div>
              <div className="activity-panel">{liveSignCards.map(renderSignCard)}</div>
            </>
          )}

          {!loading && doneSignCards.length > 0 && (
            <>
              <div className="sec-head">
                <h2 className="section-title">
                  已处理<span className="sec-num">{doneSignCards.length}</span>
                </h2>
                <span className="sec-side">只读</span>
              </div>
              <div className="activity-panel">{doneSignCards.map(renderSignCard)}</div>
            </>
          )}
        </>
      )}

      {/* ---------- 博思 · 签到 / 任务 ---------- */}
      {platform === "rencaiya" && listTab && loading && error === null && (
        <div className="empty">
          <div className="spinner" />
          <p>正在加载{tab === "sign" ? "签到活动" : "任务"}…</p>
        </div>
      )}

      {platform === "rencaiya" && listTab && !loading && items.length === 0 && (
        <div className="empty">
          <p className="big-dot">◎</p>
          <p>暂无{tab === "sign" ? "签到活动" : "任务"}</p>
        </div>
      )}

      {platform === "rencaiya" && listTab && (
        <div className="activity-panel">
          {items.map((item) => (
            <div className="activity-row" key={item.key}>
              <div className="activity-head">
                <span className="event-title">{item.title}</span>
                <span className={`status-pill pill-${item.tone}`}>{item.tag}</span>
              </div>
              <p className="activity-sub">{item.sub}</p>
              {tab === "sign" && item.activityId !== undefined && (
                <div className="activity-actions">
                  <button
                    className="btn-mini"
                    disabled={
                      codeLoading === item.activityId || signingId === item.activityId
                    }
                    onClick={() => fetchSignCode(item.activityId as number, item.title)}
                  >
                    {codeLoading === item.activityId ? "获取中…" : "获取签到码"}
                  </button>
                  {item.tone === "warn" && (
                    <button
                      className="btn-mini btn-mini-sign"
                      disabled={
                        signingId === item.activityId || codeLoading === item.activityId
                      }
                      onClick={() => void oneClickSign(item.activityId as number, item.title)}
                    >
                      {signingId === item.activityId ? "签到中…" : "一键代签"}
                    </button>
                  )}
                </div>
              )}
            </div>
          ))}
        </div>
      )}

      {code !== null && (
        <div className="modal-mask" onClick={() => setCode(null)}>
          <div className="modal" onClick={(e) => e.stopPropagation()}>
            <div className="modal-head">
              <span className="modal-title">签到码</span>
              <button
                className="modal-close"
                type="button"
                onClick={() => setCode(null)}
                aria-label="关闭"
              >
                ×
              </button>
            </div>
            <p className="sign-code-name">{code.title}</p>
            {code.value === null ? (
              <div className="spinner spinner-sm" />
            ) : (
              <div className="sign-code">{code.value}</div>
            )}
            <p className="sign-code-note">这是老师本次签到生成的四位数字</p>
          </div>
        </div>
      )}

      {showResult && homeworkQueue !== null && (
        <div className="modal-mask" onClick={() => setShowResult(false)}>
          <div className="modal modal-wide" onClick={(e) => e.stopPropagation()}>
            <div className="modal-head">
              <span className="modal-title">{homeworkQueue.homework_name || "作业结果"}</span>
              <button
                className="modal-close"
                type="button"
                onClick={() => setShowResult(false)}
                aria-label="关闭"
              >
                ×
              </button>
            </div>
            <p className="hw-summary">
              {homeworkQueue.submitted
                ? "已提交"
                : homeworkQueue.status === "failed"
                  ? `未提交：${homeworkQueue.error ?? "未知原因"}`
                  : homeworkQueue.status === "stopped"
                    ? "已停止，未提交"
                    : `答题中 ${homeworkQueue.answered}/${homeworkQueue.total}`}
            </p>
            {homeworkQueue.files.length > 0 && (
              <p className="hw-summary">已上传：{homeworkQueue.files.join("、")}</p>
            )}
            <div className="hw-result-list">
              {homeworkQueue.answers.map((a, i) => (
                <div className="hw-result" key={a.question_id}>
                  <p className="hw-result-stem">
                    {i + 1}. {a.content}
                  </p>
                  {a.options.map((o, oi) => {
                    const label = String.fromCharCode(65 + oi);
                    const picked = a.letters.includes(label);
                    return (
                      <p key={o.order_num} className={`hw-option${picked ? " picked" : ""}`}>
                        {label}. {o.content}
                      </p>
                    );
                  })}
                  <p className="hw-answer">AI 答案：{a.letters}</p>
                </div>
              ))}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

/** 时间戳 → hh:mm：扫描时刻只显示到分钟，避免占位抖动 */
function clock(ts: number): string {
  const d = new Date(ts);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}
