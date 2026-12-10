import { useMemo } from "react";

/** 画布边长与井字格布局：3×3 个点位分别落在 3 横 3 竖的交叉点上 */
const SIZE = 320;
const PAD = 46;
const CELL = (SIZE - PAD * 2) / 2;
/** 点位半径（连线两端要让出这个距离，箭头才不会钻进圆里） */
const POINT_R = 18;

/**
 * 手势编码 → 点位序列
 *
 * 学习通手势签到把 3×3 的点按「从左到右、从上到下」编号 1-9，
 * 老师公布的编码就是经过顺序，例如 `123698`。
 * 这里只做严格的格式校验：非 1-9 的字符、少于两个点、相邻重复点都直接报错，
 * 不做任何猜测或自动修正。
 */
export function parseGestureCode(raw: string): number[] {
  const code = raw.replace(/\s/g, "");
  if (code.length === 0) throw new Error("请输入手势编码");
  if (!/^[1-9]+$/.test(code)) {
    throw new Error("手势编码只能由 1-9 的数字组成（1=左上，9=右下）");
  }
  if (code.length < 2) throw new Error("手势至少需要连接两个点");

  const points = [...code].map(Number);
  for (let i = 1; i < points.length; i += 1) {
    if (points[i] === points[i - 1]) {
      throw new Error(`第 ${i} 位和第 ${i + 1} 位是同一个点，无法连线`);
    }
  }
  return points;
}

/** 点位编号 → 画布坐标 */
function coords(point: number) {
  const idx = point - 1;
  return {
    x: PAD + (idx % 3) * CELL,
    y: PAD + Math.floor(idx / 3) * CELL,
  };
}

interface Props {
  /** 已解析好的点位序列 */
  points: number[];
}

/** 九宫格手势画布：井字点 + 按顺序连线 + 箭头 + 步骤序号 */
export default function GesturePad({ points }: Props) {
  // 每一笔（相邻两点）单独算一次，箭头画在段尾
  const segments = useMemo(() => {
    const out = [];
    for (let i = 1; i < points.length; i += 1) {
      const a = coords(points[i - 1]);
      const b = coords(points[i]);
      const len = Math.hypot(b.x - a.x, b.y - a.y);
      const ux = (b.x - a.x) / len;
      const uy = (b.y - a.y) / len;
      out.push({
        step: i,
        x1: a.x + ux * POINT_R,
        y1: a.y + uy * POINT_R,
        // 终点再留 6px 给箭头本体，箭头尖端正好贴在点位边缘
        x2: b.x - ux * (POINT_R + 6),
        y2: b.y - uy * (POINT_R + 6),
        mx: (a.x + b.x) / 2,
        my: (a.y + b.y) / 2,
      });
    }
    return out;
  }, [points]);

  const visited = new Set(points);
  // 换一组编码时用序列做 key，让 SVG 元素重新挂载、动画从头再画一遍
  const seqKey = points.join("-");

  return (
    <svg
      className="gesture-pad"
      viewBox={`0 0 ${SIZE} ${SIZE}`}
      role="img"
      aria-label="手势连线图"
    >
      <defs>
        <marker
          id="gesture-arrow"
          viewBox="0 0 10 10"
          refX="9"
          refY="5"
          markerWidth="5"
          markerHeight="5"
          orient="auto-start-reverse"
        >
          <path className="gesture-arrow-head" d="M0,0 L10,5 L0,10 z" />
        </marker>
      </defs>

      {/* 井字格：3 横 3 竖 */}
      <g className="gesture-grid">
        {[0, 1, 2].map((i) => (
          <g key={i}>
            <line x1={PAD} y1={PAD + i * CELL} x2={SIZE - PAD} y2={PAD + i * CELL} />
            <line x1={PAD + i * CELL} y1={PAD} x2={PAD + i * CELL} y2={SIZE - PAD} />
          </g>
        ))}
      </g>

      {/* 连线：逐段动画画出，段尾带箭头表示方向 */}
      {segments.map((s) => (
        <line
          key={`${seqKey}-line-${s.step}`}
          className="gesture-line"
          pathLength={1}
          x1={s.x1}
          y1={s.y1}
          x2={s.x2}
          y2={s.y2}
          markerEnd="url(#gesture-arrow)"
          style={{ animationDelay: `${(s.step - 1) * 0.34}s` }}
        />
      ))}

      {/* 点位：手势经过的点位高亮，圆内数字是编码里的点位编号 */}
      {Array.from({ length: 9 }, (_, i) => i + 1).map((p) => {
        const { x, y } = coords(p);
        const on = visited.has(p);
        return (
          <g key={p}>
            <circle
              className={`gesture-node${on ? " on" : ""}`}
              cx={x}
              cy={y}
              r={POINT_R}
            />
            <text
              className={`gesture-num${on ? " on" : ""}`}
              x={x}
              y={y}
              dy="0.35em"
              textAnchor="middle"
            >
              {p}
            </text>
          </g>
        );
      })}

      {/* 步骤序号：画在每段中点，告诉你这一笔是第几步 */}
      {segments.map((s) => (
        <g
          key={`${seqKey}-step-${s.step}`}
          className="gesture-step"
          style={{ animationDelay: `${s.step * 0.34}s` }}
        >
          <circle cx={s.mx} cy={s.my} r={11} />
          <text x={s.mx} y={s.my} dy="0.35em" textAnchor="middle">
            {s.step}
          </text>
        </g>
      ))}
    </svg>
  );
}
