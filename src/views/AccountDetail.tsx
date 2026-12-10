import { useEffect, useState } from "react";
import type { AccountInfo, Course, Platform, RenCaiYaCourse, SignCourseContext } from "../types";
import { getCourses, getRenCaiYaCourses } from "../api";
import CourseDetail from "./CourseDetail";

interface Props {
  platform: Platform;
  account: AccountInfo;
  onBack: () => void;
  /** 课程页把「本课程 + 扫描结果」交给签到台 */
  onOpenSignDesk?: (ctx: SignCourseContext) => void;
}

/** 账号信息页：列出该账号的课程，点课程进入「签到活动 / 任务」分栏 */
export default function AccountDetail({ platform, account, onBack, onOpenSignDesk }: Props) {
  const [courses, setCourses] = useState<Array<Course | RenCaiYaCourse> | null>(null);
  const [selected, setSelected] = useState<Course | RenCaiYaCourse | null>(null);
  const [error, setError] = useState<string | null>(null);
  /** 是否正在请求课程列表：按钮禁用与状态条共用 */
  const [loading, setLoading] = useState(false);
  /** 上次拿到课程的时刻。课程列表不会自己刷新，界面必须把「数据有多旧」摆出来 */
  const [fetchedAt, setFetchedAt] = useState<number | null>(null);
  /** 课程检索：55 门课靠肉眼找不现实，按课名/教师过滤 */
  const [query, setQuery] = useState("");

  /** 取课程列表：进入账号时跑一次，之后只由「课程获取」按钮触发 */
  const loadCourses = async () => {
    setLoading(true);
    setError(null);
    try {
      const list =
        platform === "chaoxing"
          ? await getCourses(account.uid)
          : await getRenCaiYaCourses(account.uid);
      setCourses(list);
      setFetchedAt(Date.now());
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void loadCourses();
    // loadCourses 每次渲染都是新函数，进依赖会导致无限重取；
    // 平台或账号变化才是真正需要重新拉取的时机
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [platform, account.uid]);

  if (selected !== null) {
    return (
      <CourseDetail
        platform={platform}
        uid={account.uid}
        course={selected}
        onBack={() => setSelected(null)}
        onOpenSignDesk={onOpenSignDesk}
      />
    );
  }

  const title = platform === "chaoxing" ? "学习通账号" : "博思账号";
  /** 账号首字做头像，没名字就用 UID 首位 */
  const initial = (account.name ?? account.uid).trim().slice(0, 1) || "青";

  /** 搜索过滤：课名或教师命中即保留 */
  const q = query.trim().toLowerCase();
  const filtered = (courses ?? []).filter((c) => {
    if (q === "") return true;
    const hay = `${c.name} ${c.teacher ?? ""}`.toLowerCase();
    return hay.includes(q);
  });

  /** 博思按学期分组：同一学期的课在视觉上归为一类，顺序沿用接口返回 */
  const terms: { semester: string; items: RenCaiYaCourse[] }[] = [];
  if (platform === "rencaiya") {
    for (const c of filtered as RenCaiYaCourse[]) {
      const last = terms[terms.length - 1];
      if (last !== undefined && last.semester === c.semester) last.items.push(c);
      else terms.push({ semester: c.semester, items: [c] });
    }
  }

  return (
    <div className="page qx-courses">
      <header className="qx-hd">
        <button className="qx-back" onClick={onBack} aria-label="返回账号列表">
          ‹
        </button>
        <div className="qx-hd-main">
          <h1 className="qx-hd-title">{account.name ?? account.uid}</h1>
          <p className="qx-hd-meta">
            <span>{title}</span>
            <span className="qx-dot" />
            <span>UID {account.uid}</span>
            {(account.school ?? account.dept ?? account.stu_no) !== null && (
              <>
                <span className="qx-dot" />
                <span>
                  {[account.school, account.dept, account.stu_no !== null ? `学号 ${account.stu_no}` : null]
                    .filter((s) => s !== null && s !== "")
                    .join(" · ")}
                </span>
              </>
            )}
          </p>
        </div>
        <div className="qx-ava">{initial}</div>
      </header>

      {/* 课程列表不会自动刷新，这里明说数据有多旧；刷新只走这颗按钮 */}
      <div className="qx-fetch">
        <span className={`qx-live${loading ? " is-scanning" : ""}`} />
        <span className="qx-fetch-txt">
          {loading ? (
            "正在获取课程…"
          ) : fetchedAt === null ? (
            "尚未获取课程"
          ) : (
            <>
              上次获取 <b>{clock(fetchedAt)}</b> · 共 <b>{courses?.length ?? 0}</b> 门
            </>
          )}
        </span>
        <button className="qx-mini-btn" disabled={loading} onClick={() => void loadCourses()}>
          {loading ? "获取中…" : "课程获取"}
        </button>
      </div>

      <div className="qx-search">
        <span className="qx-search-ico">⌕</span>
        <input
          value={query}
          placeholder="搜索课程名或教师…"
          spellCheck={false}
          onChange={(e) => setQuery(e.target.value)}
        />
      </div>

      {error !== null && <div className="banner banner-error">{error}</div>}

      {courses === null && error === null && (
        <div className="empty">
          <div className="spinner" />
          <p>正在加载课程…</p>
        </div>
      )}

      {courses !== null && filtered.length === 0 && (
        <div className="empty">
          <p className="big-dot">◎</p>
          <p>{q === "" ? "这个账号还没有课程" : "没有匹配的课程"}</p>
        </div>
      )}

      {/* 学习通：两列网格；缩略图槽位优先显示序号砖，图片只是增强 */}
      {platform === "chaoxing" && filtered.length > 0 && (
        <div className="qx-grid2">
          {(filtered as Course[]).map((c, i) => (
            <button key={c.course_id} className="qx-course" onClick={() => setSelected(c)}>
              <CourseThumb url={c.image_url} index={i} />
              <div className="qx-course-info">
                <p className="qx-course-name">{c.name}</p>
                <p className="qx-course-sub">{c.teacher}</p>
              </div>
            </button>
          ))}
        </div>
      )}

      {/* 博思：按学期分组，行内只留教师（学期已升为组标题） */}
      {platform === "rencaiya" &&
        terms.map((t) => (
          <section className="qx-term" key={t.semester}>
            <div className="qx-term-hd">
              <span className="qx-term-bar" />
              <span className="qx-term-name">{t.semester}</span>
              <span className="qx-term-n">{t.items.length} 门</span>
            </div>
            {t.items.map((c) => (
              <button key={c.id} className="qx-row" onClick={() => setSelected(c)}>
                <span className="qx-row-stripe" />
                <div className="qx-row-body">
                  <p className="qx-row-title">{c.name}</p>
                  {c.teacher !== "" && (
                    <p className="qx-row-meta">
                      <span className="qx-teacher-chip">{c.teacher}</span>
                    </p>
                  )}
                </div>
                <span className="qx-row-chev">›</span>
              </button>
            ))}
          </section>
        ))}
    </div>
  );
}

/**
 * 课程缩略图槽位。
 *
 * 序号砖是默认态、图片是增强态：两者共用同一个 52×52 槽位，
 * 图片加载失败时立刻切回序号砖。这样浏览器默认的裂图图标
 * 永远不会出现——不是靠 onError 打补丁，而是槽位里本来就
 * 一直躺着一个设计好的占位块。
 */
function CourseThumb({ url, index }: { url: string; index: number }) {
  const [failed, setFailed] = useState(false);
  const showImg = url !== "" && !failed;
  return (
    <div className={`qx-thumb${showImg ? " is-img" : ""}`}>
      {showImg ? (
        <img src={url} alt="" loading="lazy" onError={() => setFailed(true)} />
      ) : (
        <span>{String(index + 1).padStart(2, "0")}</span>
      )}
    </div>
  );
}

/** hh:mm —— 课程获取状态条只关心「几点拿到的」 */
function clock(ts: number): string {
  const d = new Date(ts);
  return `${String(d.getHours()).padStart(2, "0")}:${String(
    d.getMinutes()
  ).padStart(2, "0")}`;
}
