import { useEffect } from "react";
import type { Activity } from "../types";
import { pushBackHandler } from "../backNav";

interface Props {
  icon: string;
  label: string;
  courseName: string;
  hint: string;
  activities: Activity[];
  onBack: () => void;
}

/**
 * 通用任务分类页
 *
 * 只读展示某一类活动（抢答、讨论、直播、随堂练习……）。
 * 进入本页、切分组、返回都不发请求：数据全部来自课程扫描那一次活动列表。
 * 这些类型目前没有公开的提交接口，页面负责把「有什么、什么时候、是否进行中」
 * 说清楚，并明确告诉用户去哪里完成，不假装能代操作。
 */
export default function ActivityListPage({
  icon,
  label,
  courseName,
  hint,
  activities,
  onBack,
}: Props) {
  useEffect(() => pushBackHandler(onBack), [onBack]);

  const live = activities.filter((a) => a.status === 1);
  const ended = activities.filter((a) => a.status !== 1);

  const renderItem = (act: Activity) => {
    const isLive = act.status === 1;
    return (
      <div
        className="activity-row"
        key={act.id}
        style={isLive ? undefined : { opacity: 0.68 }}
      >
        <div className="activity-head">
          <span className="event-title">{act.name_one || act.name_two || label}</span>
          <span className={`status-pill pill-${isLive ? "live" : "end"}`}>
            {isLive ? "进行中" : "已结束"}
          </span>
        </div>
        <p className="activity-sub">
          <span>{act.name_two !== "" ? act.name_two : "无副标题"}</span>
          <span>{clock(act.start_time)}</span>
        </p>
      </div>
    );
  };

  return (
    <div className="page">
      <header className="page-head">
        <button className="icon-btn" onClick={onBack} aria-label="返回课程">
          ‹
        </button>
        <div className="detail-title">
          <h1 className="logo logo-sm">
            {icon} · {label}
          </h1>
          <p className="tagline">{courseName}</p>
        </div>
      </header>

      <div className="fetch-bar">
        <span className="live-dot is-idle" />
        <span className="fetch-text">
          共 {activities.length} 项 · {live.length} 项进行中
        </span>
      </div>

      <div className="banner banner-note">{hint}</div>

      {activities.length === 0 && (
        <div className="empty">
          <p className="big-dot">◎</p>
          <p>这门课没有{label}</p>
        </div>
      )}

      {live.length > 0 && (
        <>
          <div className="sec-head">
            <h2 className="section-title">
              进行中<span className="sec-num">{live.length}</span>
            </h2>
            <span className="sec-side">只读</span>
          </div>
          <div className="activity-panel">{live.map(renderItem)}</div>
        </>
      )}

      {ended.length > 0 && (
        <>
          <div className="sec-head">
            <h2 className="section-title">
              已结束<span className="sec-num">{ended.length}</span>
            </h2>
            <span className="sec-side">只读</span>
          </div>
          <div className="activity-panel">{ended.map(renderItem)}</div>
        </>
      )}
    </div>
  );
}

/** 时间戳 → hh:mm */
function clock(ts: number): string {
  const d = new Date(ts);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}
