interface Props {
  /** 左侧方形徽标文字 */
  badge: string;
  name: string;
  note: string;
  onOpen: () => void;
  busy?: boolean;
  /**
   * 徽章语义色，替代原来清一色的蓝色：
   * - plat  平台入口（玉实心）
   * - tool  工具（玉描边）
   * - agent 智能体（琥珀实心）
   */
  variant?: "plat" | "tool" | "agent";
  /** 宽卡：占满整行，右侧换成胶囊按钮（智能体配置这类"进入二级"的入口） */
  wide?: boolean;
  /** 追加的卡片主题类（如科研助手的白配玉绿） */
  className?: string;
}

/** 平台入口卡片：独立于账号卡片，点开进入对应平台的网页版 */
export default function PlatformCard({
  badge,
  name,
  note,
  onOpen,
  busy = false,
  variant = "plat",
  wide = false,
  className,
}: Props) {
  return (
    <button
      type="button"
      className={`qx-entry${wide ? " is-wide" : ""}${className ? ` ${className}` : ""}`}
      onClick={onOpen}
      disabled={busy}
    >
      <span className={`qx-badge is-${variant}`}>{badge}</span>
      <span className="qx-entry-txt">
        <span className="qx-entry-nm">{name}</span>
        <span className="qx-entry-ds">{note}</span>
      </span>
      <span className={`qx-entry-go${wide ? " is-pill" : ""}`}>
        {busy ? "…" : wide ? "进入配置" : "›"}
      </span>
    </button>
  );
}
