import PlatformCard from "../components/PlatformCard";
import { isAndroidClient } from "../api";

interface Props {
  onBack: () => void;
  onAnswerAgent: () => void;
  onInterviewAgent: () => void;
}

/**
 * 智能体列表
 *
 * 平台页只保留一个「智能体配置」入口，各智能体的差异化配置收在这一页。
 * 这样每新增一个智能体只是多一张卡，平台页的入口数量不会跟着膨胀。
 */
export default function AgentList({ onBack, onAnswerAgent, onInterviewAgent }: Props) {
  return (
    <div className="page">
      <header className="page-head">
        <button className="icon-btn" onClick={onBack} aria-label="返回平台列表">
          ‹
        </button>
        <div className="detail-title">
          <h1 className="logo logo-sm">智能体</h1>
          <p className="tagline">每个智能体独立配置，互不影响</p>
        </div>
      </header>

      <section className="platform-section">
        <p className="section-label">已接入</p>
        <PlatformCard
          badge="答"
          name="答题助手"
          note="模型接入 · 学生信息 · 答题节奏"
          onOpen={onAnswerAgent}
        />
        {/* 面试助手的采集与悬浮窗只有桌面端具备，安卓不放入口 */}
        {!isAndroidClient() && (
          <PlatformCard
            badge="面"
            name="面试助手"
            note="声音转文字 · 讯飞实时听写"
            onOpen={onInterviewAgent}
          />
        )}
      </section>
    </div>
  );
}
