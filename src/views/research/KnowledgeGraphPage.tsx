import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
} from "react";
import { clientDiag, knowledgeGraph } from "../../api";
import { ensureKnowledgeAutoSync } from "./knowledgeIndex";
import type {
  KnowledgeGraphEdge,
  KnowledgeGraphNode,
  KnowledgeGraphView,
} from "../../api";

interface Props {
  sessionId?: string | null;
  running?: boolean;
  focusNodeId?: string | null;
  onBackToChat: () => void;
  onOpenKnowledge: (docId?: string | null, chunkId?: string | null) => void;
}

interface LayoutNode extends KnowledgeGraphNode {
  x: number;
  y: number;
  z: number;
  r: number;
  sub: string;
  /** 原始布局锚点（流体回弹与视野拨开都以它为基准） */
  hx: number;
  hy: number;
  hz: number;
  /** 当前流体目标点 */
  tx: number;
  ty: number;
  tz: number;
  vx: number;
  vy: number;
  vz: number;
  phase: number;
  /** 被选中节点 / 邻域流体编队：目标不随云雾衰减回弹 */
  focusAnchor: boolean;
}

interface CameraPoint {
  x1: number;
  y2: number;
  z2: number;
  px: number;
  py: number;
  s: number;
}

interface GraphViewState {
  yaw: number;
  pitch: number;
  k: number;
  ox: number;
  oy: number;
}

type SelectedItem = { type: "node" | "edge"; id: string } | null;

type DragState =
  | { type: "orbit"; lastX: number; lastY: number }
  | { type: "node"; id: string; lastX: number; lastY: number; startX: number; startY: number };

const GRAPH_CX = 380;
const GRAPH_CY = 280;
const GRAPH_FOCAL = 720;
const GRAPH_FIT = 0.76;
/** 选中节点被“抓”到用户眼前时的相机空间深度（数值越大离视点越近） */
const FRONT_DEPTH = 218;

const NODE_COLORS: Record<string, string> = {
  paper: "#106848",
  concept: "#7c5cd6",
  method: "#d98a2b",
  author: "#4f7fe8",
  venue: "#128070",
};

const NODE_LABEL: Record<string, string> = {
  paper: "文献",
  concept: "概念",
  method: "方法/指标",
  author: "作者",
  venue: "期刊/会议",
};

const NODE_TYPE_ORDER = ["paper", "concept", "method", "author", "venue"];

const REL_LEGEND: Array<[string, string]> = [
  ["#106848", "mentions / 概念提及"],
  ["#7c5cd6", "cooccurs / 同块共现"],
  ["#d98a2b", "authored_by / published_in"],
  ["#4f7fe8", "cites / related_to"],
];

function nodeColor(type: string): string {
  return NODE_COLORS[type] ?? "#106848";
}

function nodeLabel(type: string): string {
  return NODE_LABEL[type] ?? type;
}

function graphHashText(str: string): number {
  let h = 2166136261 >>> 0;
  for (let i = 0; i < str.length; i += 1) {
    h ^= str.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

function graphRand(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function radiusOf(node: KnowledgeGraphNode): number {
  const degree = node.degree ?? 0;
  switch (node.nodeType) {
    case "paper":
      return 18 + Math.min(9, degree);
    case "concept":
      return 13 + Math.min(8, degree * 0.8);
    case "method":
      return 13 + Math.min(7, degree * 0.7);
    case "author":
    case "venue":
      return 11 + Math.min(4, degree * 0.5);
    default:
      return 13 + Math.min(6, degree * 0.5);
  }
}

function layoutGraph(data: KnowledgeGraphView): LayoutNode[] {
  const count = data.nodes.length;
  if (count === 0) return [];
  const indexById = new Map(data.nodes.map((node, index) => [node.id, index]));
  const rnd = graphRand(0x5eed2026);
  const pos = data.nodes.map((node, index) => {
    const random = graphRand(graphHashText(node.id));
    const yy = 1 - (count > 1 ? (index / (count - 1)) * 2 : 0);
    const ring = Math.sqrt(Math.max(0, 1 - yy * yy));
    const theta = index * 2.399963229728653 + random() * 0.42;
    const radius = 120 + rnd() * 70;
    return {
      x: Math.cos(theta) * ring * radius + (random() - 0.5) * 42,
      y: yy * 105 + (random() - 0.5) * 34,
      z: Math.sin(theta) * ring * radius + (random() - 0.5) * 42,
    };
  });
  const links: Array<[number, number]> = [];
  for (const edge of data.edges) {
    const a = indexById.get(edge.src);
    const b = indexById.get(edge.dst);
    if (a !== undefined && b !== undefined) links.push([a, b]);
  }
  const k = 142 + Math.min(88, count);
  const minDistance = 32 + Math.min(38, Math.sqrt(count) * 3.4);
  const iterations = 320;
  const fx = new Array<number>(count).fill(0);
  const fy = new Array<number>(count).fill(0);
  const fz = new Array<number>(count).fill(0);
  for (let it = 0; it < iterations; it += 1) {
    fx.fill(0);
    fy.fill(0);
    fz.fill(0);
    for (let i = 0; i < count; i += 1) {
      for (let j = i + 1; j < count; j += 1) {
        let dx = pos[i].x - pos[j].x;
        let dy = pos[i].y - pos[j].y;
        let dz = pos[i].z - pos[j].z;
        let d = Math.sqrt(dx * dx + dy * dy + dz * dz);
        if (d < 0.01) {
          dx = 0.01;
          dy = 0.01;
          dz = 0.01;
          d = 0.0173;
        }
        const rep = (k * k) / Math.max(minDistance, d);
        const ux = dx / d;
        const uy = dy / d;
        const uz = dz / d;
        fx[i] += ux * rep;
        fy[i] += uy * rep;
        fz[i] += uz * rep;
        fx[j] -= ux * rep;
        fy[j] -= uy * rep;
        fz[j] -= uz * rep;
      }
    }
    for (const [a, b] of links) {
      const dx = pos[b].x - pos[a].x;
      const dy = pos[b].y - pos[a].y;
      const dz = pos[b].z - pos[a].z;
      const d = Math.sqrt(dx * dx + dy * dy + dz * dz) || 0.01;
      const att = (d * d) / k;
      const ux = dx / d;
      const uy = dy / d;
      const uz = dz / d;
      fx[a] += ux * att;
      fy[a] += uy * att;
      fz[a] += uz * att;
      fx[b] -= ux * att;
      fy[b] -= uy * att;
      fz[b] -= uz * att;
    }
    for (let i = 0; i < count; i += 1) {
      fx[i] -= pos[i].x * 0.3;
      fy[i] -= pos[i].y * 0.3;
      fz[i] -= pos[i].z * 0.3;
    }
    const step = 0.052 * (1 - it / iterations) + 0.012;
    for (let i = 0; i < count; i += 1) {
      let vx = fx[i] * step;
      let vy = fy[i] * step;
      let vz = fz[i] * step;
      const vm = Math.sqrt(vx * vx + vy * vy + vz * vz);
      if (vm > 30) {
        vx = (vx / vm) * 30;
        vy = (vy / vm) * 30;
        vz = (vz / vm) * 30;
      }
      pos[i].x += vx;
      pos[i].y += vy;
      pos[i].z += vz;
      const rr = Math.sqrt(pos[i].x * pos[i].x + pos[i].y * pos[i].y + pos[i].z * pos[i].z);
      if (rr > 250) {
        const f = 250 / rr;
        pos[i].x *= f;
        pos[i].y *= f;
        pos[i].z *= f;
      }
    }
  }
  let minX = Infinity;
  let maxX = -Infinity;
  let minY = Infinity;
  let maxY = -Infinity;
  let minZ = Infinity;
  let maxZ = -Infinity;
  pos.forEach((p) => {
    minX = Math.min(minX, p.x);
    maxX = Math.max(maxX, p.x);
    minY = Math.min(minY, p.y);
    maxY = Math.max(maxY, p.y);
    minZ = Math.min(minZ, p.z);
    maxZ = Math.max(maxZ, p.z);
  });
  const midX = (minX + maxX) / 2;
  const midY = (minY + maxY) / 2;
  const midZ = (minZ + maxZ) / 2;
  const ax = Math.max(1, (maxX - minX) / 2);
  const ay = Math.max(1, (maxY - minY) / 2);
  const az = Math.max(1, (maxZ - minZ) / 2);
  const spread = Math.min(1.22, Math.max(1, Math.sqrt(count / 22)));
  const TX = 182 * spread;
  const TY = 148 * spread;
  const TZ = 176 * spread;
  const nodeScale = Math.max(0.7, Math.min(1, 22 / Math.sqrt(count)));
  return data.nodes.map((node, index) => {
    const x = GRAPH_CX + (pos[index].x - midX) * (TX / ax);
    const y = GRAPH_CY + (pos[index].y - midY) * (TY / ay);
    const z = (pos[index].z - midZ) * (TZ / az);
    const phase = (graphHashText(node.id) % 1000) / 1000;
    return {
      ...node,
      x,
      y,
      z,
      hx: x,
      hy: y,
      hz: z,
      tx: x,
      ty: y,
      tz: z,
      vx: 0,
      vy: 0,
      vz: 0,
      phase,
      focusAnchor: false,
      r: radiusOf(node) * nodeScale,
      sub: `${nodeLabel(node.nodeType)}${node.docId ? ` · 文档 ${node.docId}` : ` · ${node.degree ?? 0} 条关联`}`,
    };
  });
}

function projectNode(
  node: { x: number; y: number; z?: number },
  view: GraphViewState,
): { x: number; y: number; s: number; depth: number } {
  const wx = node.x - GRAPH_CX;
  const wy = node.y - GRAPH_CY;
  const wz = node.z ?? 0;
  const cy = Math.cos(view.yaw);
  const sy = Math.sin(view.yaw);
  const cp = Math.cos(view.pitch);
  const sp = Math.sin(view.pitch);
  const x1 = cy * wx + sy * wz;
  const z1 = -sy * wx + cy * wz;
  const y2 = cp * wy - sp * z1;
  const z2 = sp * wy + cp * z1;
  const persp = GRAPH_FOCAL / Math.max(260, GRAPH_FOCAL - z2);
  return {
    x: GRAPH_CX + view.ox + x1 * persp * view.k * GRAPH_FIT,
    y: GRAPH_CY + view.oy + y2 * persp * view.k * GRAPH_FIT,
    s: persp * view.k * GRAPH_FIT,
    depth: z2,
  };
}

function depthNorm(depth: number): number {
  return Math.max(0, Math.min(1, (depth + 220) / 440));
}

function cameraFromWorld(
  node: { x: number; y: number; z?: number },
  view: GraphViewState,
): CameraPoint {
  const wx = node.x - GRAPH_CX;
  const wy = node.y - GRAPH_CY;
  const wz = node.z ?? 0;
  const cy = Math.cos(view.yaw);
  const sy = Math.sin(view.yaw);
  const cp = Math.cos(view.pitch);
  const sp = Math.sin(view.pitch);
  const x1 = cy * wx + sy * wz;
  const z1 = -sy * wx + cy * wz;
  const y2 = cp * wy - sp * z1;
  const z2 = sp * wy + cp * z1;
  const persp = GRAPH_FOCAL / Math.max(260, GRAPH_FOCAL - z2);
  const s = persp * view.k * GRAPH_FIT;
  return {
    x1,
    y2,
    z2,
    px: GRAPH_CX + view.ox + x1 * s,
    py: GRAPH_CY + view.oy + y2 * s,
    s,
  };
}

/** 相机空间坐标（x1 右 / y2 下 / z2 朝向观察者）还原为世界坐标 */
function worldFromCamera(
  x1: number,
  y2: number,
  z2: number,
  view: GraphViewState,
): { x: number; y: number; z: number } {
  const cy = Math.cos(view.yaw);
  const sy = Math.sin(view.yaw);
  const cp = Math.cos(view.pitch);
  const sp = Math.sin(view.pitch);
  const wy = cp * y2 + sp * z2;
  const z1 = -sp * y2 + cp * z2;
  const wx = cy * x1 - sy * z1;
  const wz = sy * x1 + cy * z1;
  return { x: GRAPH_CX + wx, y: GRAPH_CY + wy, z: wz };
}

/** 屏幕水平/垂直方向对应的世界基向量 */
function cameraAxes(view: GraphViewState): {
  right: { x: number; y: number; z: number };
  up: { x: number; y: number; z: number };
} {
  const cy = Math.cos(view.yaw);
  const sy = Math.sin(view.yaw);
  const cp = Math.cos(view.pitch);
  const sp = Math.sin(view.pitch);
  return {
    right: { x: cy, y: 0, z: sy },
    up: { x: sp * sy, y: cp, z: -sp * cy },
  };
}

function clampTarget(node: LayoutNode) {
  node.tx = Math.max(24, Math.min(736, node.tx));
  node.ty = Math.max(20, Math.min(540, node.ty));
  node.tz = Math.max(-278, Math.min(278, node.tz));
}

function toSvgPoint(svg: SVGSVGElement, clientX: number, clientY: number): { x: number; y: number } {
  const ctm = svg.getScreenCTM();
  if (!ctm) return { x: GRAPH_CX, y: GRAPH_CY };
  const pt = svg.createSVGPoint();
  pt.x = clientX;
  pt.y = clientY;
  const transformed = pt.matrixTransform(ctm.inverse());
  return { x: transformed.x, y: transformed.y };
}

function parseMeta(metaJson: string): Record<string, unknown> | null {
  try {
    const value = JSON.parse(metaJson) as unknown;
    return value && typeof value === "object" ? (value as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

export default function KnowledgeGraphPage({
  sessionId,
  running = false,
  focusNodeId,
  onBackToChat,
  onOpenKnowledge,
}: Props) {
  const [graph, setGraph] = useState<KnowledgeGraphView | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [selected, setSelected] = useState<SelectedItem>(null);
  const [typeFilter, setTypeFilter] = useState("all");
  const [orbiting, setOrbiting] = useState(false);
  const [searchText, setSearchText] = useState("");
  const [notice, setNotice] = useState<string | null>(null);

  const nodesRef = useRef<LayoutNode[]>([]);
  const nodeMapRef = useRef<Map<string, LayoutNode>>(new Map());
  const edgesRef = useRef<KnowledgeGraphEdge[]>([]);
  const viewRef = useRef<GraphViewState>({ yaw: 0.52, pitch: 0.32, k: 1, ox: 0, oy: 0 });
  const draggingRef = useRef(false);
  const orbitResumeRef = useRef(0);
  const dragRef = useRef<DragState | null>(null);
  const movedRef = useRef(false);
  const suppressClickRef = useRef(false);
  const appliedFocusRef = useRef<string | null>(null);
  const lastGraphSigRef = useRef<string>("");
  const selectedNodeIdRef = useRef<string | null>(null);
  const flowSeedRef = useRef(0);

  const svgRef = useRef<SVGSVGElement | null>(null);
  const conePulseRef = useRef<HTMLDivElement | null>(null);
  const zoomLabelRef = useRef<HTMLSpanElement | null>(null);
  const nodeElsRef = useRef<Map<string, SVGGElement>>(new Map());
  const edgeElsRef = useRef<Map<string, SVGLineElement>>(new Map());
  const guideElsRef = useRef<Map<string, SVGPolylineElement>>(new Map());

  const showNotice = (message: string) => setNotice(message);

  const applyScene = useCallback(() => {
    const svg = svgRef.current;
    if (!svg) return;
    const view = viewRef.current;
    const R = 238;
    const ringDefs: Record<string, (t: number) => [number, number, number]> = {
      xy: (t) => [R * Math.cos(t), R * Math.sin(t), 0],
      xz: (t) => [R * Math.cos(t), 0, R * Math.sin(t)],
      yz: (t) => [0, R * Math.sin(t), R * Math.cos(t)],
    };
    for (const [ring, el] of guideElsRef.current) {
      const fn = ringDefs[ring];
      if (!fn) continue;
      let points = "";
      for (let i = 0; i <= 64; i += 1) {
        const t = (i / 64) * Math.PI * 2;
        const [px, py, pz] = fn(t);
        const p = projectNode({ x: GRAPH_CX + px, y: GRAPH_CY + py, z: pz }, view);
        points += `${p.x.toFixed(0)},${p.y.toFixed(0)} `;
      }
      el.setAttribute("points", points.trim());
    }
    for (const edge of edgesRef.current) {
      const el = edgeElsRef.current.get(edge.id);
      if (!el) continue;
      const a = nodeMapRef.current.get(edge.src);
      const b = nodeMapRef.current.get(edge.dst);
      if (!a || !b) continue;
      const pa = projectNode(a, view);
      const pb = projectNode(b, view);
      el.setAttribute("x1", pa.x.toFixed(1));
      el.setAttribute("y1", pa.y.toFixed(1));
      el.setAttribute("x2", pb.x.toFixed(1));
      el.setAttribute("y2", pb.y.toFixed(1));
      el.setAttribute("stroke-width", Math.max(0.65, 0.7 + ((pa.s + pb.s) / 2) * 0.62).toFixed(2));
      el.setAttribute(
        "stroke-opacity",
        (0.42 + ((depthNorm(pa.depth) + depthNorm(pb.depth)) / 2) * 0.48).toFixed(2),
      );
    }
    for (const node of nodesRef.current) {
      const el = nodeElsRef.current.get(node.id);
      if (!el) continue;
      const p = projectNode(node, view);
      el.setAttribute("transform", `translate(${p.x.toFixed(1)},${p.y.toFixed(1)})`);
      const isSel = el.classList.contains("sel");
      const dNorm = depthNorm(p.depth);
      const circle = el.querySelector("circle");
      const r = Math.max(5, node.r * p.s);
      if (circle) {
        circle.setAttribute("r", r.toFixed(1));
        circle.setAttribute("fill-opacity", isSel ? "1" : (0.46 + dNorm * 0.46).toFixed(2));
      }
      const text = el.querySelector("text");
      if (text) {
        const fs = isSel
          ? Math.max(10, Math.min(16, 10.8 * p.s))
          : Math.max(7, Math.min(12.5, 9.6 * p.s));
        text.setAttribute("y", (r + 12 * Math.max(0.74, Math.min(1.12, p.s))).toFixed(1));
        text.style.fontSize = `${fs.toFixed(1)}px`;
        text.style.fillOpacity = isSel ? "1" : (0.48 + dNorm * 0.42).toFixed(2);
      }
    }
    const selId = selectedNodeIdRef.current;
    if (selId) {
      const selEl = nodeElsRef.current.get(selId);
      const parent = selEl?.parentNode;
      if (selEl && parent && parent.lastElementChild !== selEl) parent.appendChild(selEl);
    }
    if (zoomLabelRef.current) zoomLabelRef.current.textContent = `${Math.round(view.k * 100)}%`;
  }, []);

  const resetFlowTargets = useCallback(() => {
    for (const node of nodesRef.current) {
      node.focusAnchor = false;
      node.tx = node.hx;
      node.ty = node.hy;
      node.tz = node.hz;
    }
  }, []);

  /** 视野锥体碰撞：缩放时把焦点附近阻碍视野的节点向外拨开，像拨开云雾 */
  const pushViewCone = useCallback((px: number, py: number, zoomGain: number) => {
    const nodes = nodesRef.current;
    if (!nodes.length || zoomGain <= 1.01) return;
    const pulseEl = conePulseRef.current;
    const svg = svgRef.current;
    if (pulseEl && svg) {
      const ctm = svg.getScreenCTM();
      const canvas = svg.parentElement;
      if (ctm && canvas) {
        const pt = svg.createSVGPoint();
        pt.x = px;
        pt.y = py;
        const screen = pt.matrixTransform(ctm);
        const rect = canvas.getBoundingClientRect();
        pulseEl.style.left = `${screen.x - rect.left}px`;
        pulseEl.style.top = `${screen.y - rect.top}px`;
        pulseEl.classList.remove("pulse");
        void pulseEl.offsetWidth;
        pulseEl.classList.add("pulse");
      }
    }
    const view = viewRef.current;
    const { right, up } = cameraAxes(view);
    const selectedId = selectedNodeIdRef.current;
    const coneRadius = 178;
    const gain = Math.min(2.4, (zoomGain - 1) * 9.5);
    for (const node of nodes) {
      if (node.id === selectedId) continue;
      const p = cameraFromWorld(node, view);
      const dx = p.px - px;
      const dy = p.py - py;
      const dist = Math.hypot(dx, dy);
      if (dist >= coneRadius) continue;
      const falloff = Math.pow(1 - dist / coneRadius, 1.3);
      const angle = dist > 0.01 ? Math.atan2(dy, dx) : node.phase * Math.PI * 2;
      const ux = Math.cos(angle);
      const uy = Math.sin(angle);
      const scale = Math.max(0.32, p.s);
      const pushPx = (2.2 + 8.6 * falloff) * gain;
      const pushWorld = pushPx / scale;
      const wx = right.x * ux + up.x * uy;
      const wy = right.y * ux + up.y * uy;
      const wz = right.z * ux + up.z * uy;
      node.tx += wx * pushWorld;
      node.ty += wy * pushWorld;
      node.tz += wz * pushWorld;
      clampTarget(node);
      const impulse = pushWorld * 2.5;
      node.vx += wx * impulse;
      node.vy += wy * impulse;
      node.vz += wz * impulse;
    }
  }, []);

  /** 抓阄式流体位移：选中节点飞到眼前，邻居围绕形成流体编队，波纹推动周围节点 */
  const applyFocusFlow = useCallback((nodeId: string | null) => {
    const nodes = nodesRef.current;
    const map = nodeMapRef.current;
    if (!nodes.length) return;
    flowSeedRef.current += 1;
    resetFlowTargets();
    if (!nodeId) return;
    const focus = map.get(nodeId);
    if (!focus) return;

    const view = viewRef.current;
    const { right, up } = cameraAxes(view);
    const viewUnit = GRAPH_FOCAL / Math.max(260, GRAPH_FOCAL - FRONT_DEPTH);
    const unitScale = Math.max(0.16, viewUnit * view.k * GRAPH_FIT);
    const centerX1 = -view.ox / unitScale;
    const centerY2 = -view.oy / unitScale;
    const front = worldFromCamera(centerX1, centerY2, FRONT_DEPTH, view);
    focus.focusAnchor = true;
    focus.tx = Math.max(24, Math.min(736, front.x));
    focus.ty = Math.max(20, Math.min(540, front.y));
    focus.tz = Math.max(-278, Math.min(278, front.z));
    focus.vx += (focus.tx - focus.x) * 1.55;
    focus.vy += (focus.ty - focus.y) * 1.55;
    focus.vz += (focus.tz - focus.z) * 1.55;

    const neighborIds = new Set<string>();
    for (const edge of edgesRef.current) {
      if (edge.src === nodeId) neighborIds.add(edge.dst);
      else if (edge.dst === nodeId) neighborIds.add(edge.src);
    }
    neighborIds.delete(nodeId);
    const neighbors = [...neighborIds]
      .map((id) => map.get(id))
      .filter((item): item is LayoutNode => !!item);
    const focusCam = cameraFromWorld(focus, view);
    const neighborCam = new Map(
      neighbors.map((item) => [item.id, cameraFromWorld(item, view)]),
    );
    neighbors.sort((a, b) => {
      const ca = neighborCam.get(a.id)!;
      const cb = neighborCam.get(b.id)!;
      const aa = Math.atan2(ca.y2 - focusCam.y2, ca.x1 - focusCam.x1);
      const ab = Math.atan2(cb.y2 - focusCam.y2, cb.x1 - focusCam.x1);
      return aa - ab;
    });
    const rnd = graphRand(0x9e3779b9 ^ (flowSeedRef.current * 7919));
    const count = neighbors.length;
    neighbors.forEach((neighbor, index) => {
      const baseAngle =
        count > 0 ? (index / count) * Math.PI * 2 : 0;
      const angle =
        baseAngle -
        Math.PI / 2 +
        (rnd() - 0.5) * Math.min(0.55, 1.8 / Math.max(1, count));
      const ringRadius =
        64 + Math.min(34, count * 2.6) + (index % 2 === 0 ? 0 : 24) + rnd() * 14;
      const depth = FRONT_DEPTH - 24 - (index % 3) * 28 - rnd() * 12;
      const persp = GRAPH_FOCAL / Math.max(260, GRAPH_FOCAL - depth);
      const screenUnit = Math.max(0.16, persp * view.k * GRAPH_FIT);
      const camX =
        -view.ox / screenUnit + (Math.cos(angle) * ringRadius) / screenUnit;
      const camY =
        -view.oy / screenUnit + (Math.sin(angle) * ringRadius) / screenUnit;
      const point = worldFromCamera(camX, camY, depth, view);
      neighbor.focusAnchor = true;
      neighbor.tx = Math.max(24, Math.min(736, point.x));
      neighbor.ty = Math.max(20, Math.min(540, point.y));
      neighbor.tz = Math.max(-278, Math.min(278, point.z));
      const pull = 0.85;
      neighbor.vx += (neighbor.tx - neighbor.x) * pull;
      neighbor.vy += (neighbor.ty - neighbor.y) * pull;
      neighbor.vz += (neighbor.tz - neighbor.z) * pull;
      const swirl = (index % 2 === 0 ? 1 : -1) * 28;
      neighbor.vx += right.x * Math.cos(angle + Math.PI / 2) * swirl;
      neighbor.vy += right.y * Math.cos(angle + Math.PI / 2) * swirl;
      neighbor.vz += right.z * Math.cos(angle + Math.PI / 2) * swirl;
      neighbor.vx += up.x * Math.sin(angle + Math.PI / 2) * swirl;
      neighbor.vy += up.y * Math.sin(angle + Math.PI / 2) * swirl;
      neighbor.vz += up.z * Math.sin(angle + Math.PI / 2) * swirl;
    });

    const waveRadius = 270;
    for (const node of nodes) {
      if (node.id === nodeId || neighborIds.has(node.id)) continue;
      const p = cameraFromWorld(node, view);
      const dx = p.px - focusCam.px;
      const dy = p.py - focusCam.py;
      const dist = Math.hypot(dx, dy);
      if (dist >= waveRadius || dist < 1) continue;
      const falloff = Math.pow(1 - dist / waveRadius, 1.7);
      const ux = dx / dist;
      const uy = dy / dist;
      const scale = Math.max(0.32, p.s);
      const offsetWorld = (9 * falloff) / scale;
      const wx = right.x * ux + up.x * uy;
      const wy = right.y * ux + up.y * uy;
      const wz = right.z * ux + up.z * uy;
      node.tx += wx * offsetWorld;
      node.ty += wy * offsetWorld;
      node.tz += wz * offsetWorld;
      clampTarget(node);
      const impulse = (46 * falloff) / scale;
      node.vx += wx * impulse;
      node.vy += wy * impulse;
      node.vz += wz * impulse;
    }
  }, [resetFlowTargets]);

  /** 每帧流体物理：目标弹簧 + 阻尼 + 屏幕空间碰撞排斥 + 缓慢回流 */
  const simulateNodes = useCallback((dtMs: number, now: number) => {
    const nodes = nodesRef.current;
    if (!nodes.length) return;
    const dt = Math.min(0.045, Math.max(0.001, dtMs / 1000));
    const view = viewRef.current;
    const { right, up } = cameraAxes(view);
    const time = now * 0.001;
    const focusActive = !!selectedNodeIdRef.current;
    const relax = Math.exp(-0.52 * dt);
    for (const node of nodes) {
      if (!node.focusAnchor) {
        node.tx = node.hx + (node.tx - node.hx) * relax;
        node.ty = node.hy + (node.ty - node.hy) * relax;
        node.tz = node.hz + (node.tz - node.hz) * relax;
        if (Math.abs(node.tx - node.hx) < 0.04) node.tx = node.hx;
        if (Math.abs(node.ty - node.hy) < 0.04) node.ty = node.hy;
        if (Math.abs(node.tz - node.hz) < 0.04) node.tz = node.hz;
      }
      const stiffness = node.focusAnchor ? 10.2 : 7.4;
      node.vx += (node.tx - node.x) * stiffness * dt;
      node.vy += (node.ty - node.y) * stiffness * dt;
      node.vz += (node.tz - node.z) * stiffness * dt;
      const drift = focusActive ? 15 : 3.4;
      node.vx += Math.sin(time * 0.91 + node.phase * 6.1) * drift * dt;
      node.vy += Math.cos(time * 0.77 + node.phase * 4.7) * drift * dt;
      node.vz += Math.sin(time * 0.63 + node.phase * 5.3) * drift * 0.65 * dt;
      const damping = Math.exp(-(node.focusAnchor ? 3.7 : 4.4) * dt);
      node.vx *= damping;
      node.vy *= damping;
      node.vz *= damping;
      const speed = Math.hypot(node.vx, node.vy, node.vz);
      if (speed > 520) {
        const k = 520 / speed;
        node.vx *= k;
        node.vy *= k;
        node.vz *= k;
      }
      node.x += node.vx * dt;
      node.y += node.vy * dt;
      node.z += node.vz * dt;
      if (node.x < 24) {
        node.x = 24;
        node.vx *= -0.25;
      } else if (node.x > 736) {
        node.x = 736;
        node.vx *= -0.25;
      }
      if (node.y < 20) {
        node.y = 20;
        node.vy *= -0.25;
      } else if (node.y > 540) {
        node.y = 540;
        node.vy *= -0.25;
      }
      if (node.z < -278) {
        node.z = -278;
        node.vz *= -0.25;
      } else if (node.z > 278) {
        node.z = 278;
        node.vz *= -0.25;
      }
    }

    const infos = nodes.map((node) => {
      const cam = cameraFromWorld(node, view);
      return {
        node,
        px: cam.px,
        py: cam.py,
        scale: Math.max(0.28, cam.s),
        rad: Math.max(5, node.r * Math.max(0.35, cam.s)),
      };
    });
    const draggedId = dragRef.current?.type === "node" ? dragRef.current.id : null;
    for (let i = 0; i < infos.length; i += 1) {
      for (let j = i + 1; j < infos.length; j += 1) {
        const a = infos[i];
        const b = infos[j];
        const dx = b.px - a.px;
        const dy = b.py - a.py;
        const dist = Math.hypot(dx, dy);
        const minDist = (a.rad + b.rad) * 1.16 + 4;
        if (dist >= minDist) continue;
        const overlap = minDist - dist;
        const ux = dist > 0.01 ? dx / dist : Math.cos((i + j) * 1.618);
        const uy = dist > 0.01 ? dy / dist : Math.sin((i + j) * 1.618);
        const ax = right.x * ux + up.x * uy;
        const ay = right.y * ux + up.y * uy;
        const az = right.z * ux + up.z * uy;
        const wa = a.node.id === draggedId ? 0 : 1;
        const wb = b.node.id === draggedId ? 0 : 1;
        if (wa > 0) {
          const moveA = (overlap * 0.26) / a.scale;
          a.node.x -= ax * moveA;
          a.node.y -= ay * moveA;
          a.node.z -= az * moveA;
          const kick = overlap * 2.1;
          a.node.vx -= ax * kick;
          a.node.vy -= ay * kick;
          a.node.vz -= az * kick;
        }
        if (wb > 0) {
          const moveB = (overlap * 0.26) / b.scale;
          b.node.x += ax * moveB;
          b.node.y += ay * moveB;
          b.node.z += az * moveB;
          const kick = overlap * 2.1;
          b.node.vx += ax * kick;
          b.node.vy += ay * kick;
          b.node.vz += az * kick;
        }
      }
    }
  }, []);

  const fitViewBox = useCallback(() => {
    const svg = svgRef.current;
    if (!svg) return;
    const rect = svg.getBoundingClientRect();
    const aspect = rect.width > 0 && rect.height > 0 ? rect.width / rect.height : 760 / 560;
    const half = 240;
    let W = half * 2;
    let H = half * 2;
    if (aspect < 1) H = W / aspect;
    else W = H * aspect;
    svg.setAttribute(
      "viewBox",
      `${(GRAPH_CX - W / 2).toFixed(1)} ${(GRAPH_CY - H / 2).toFixed(1)} ${W.toFixed(1)} ${H.toFixed(1)}`,
    );
  }, []);

  const zoomAt = useCallback(
    (px: number, py: number, factor: number) => {
      const view = viewRef.current;
      const nextK = Math.max(0.45, Math.min(2.8, view.k * factor));
      const ratio = nextK / view.k;
      view.ox = px - GRAPH_CX - (px - GRAPH_CX - view.ox) * ratio;
      view.oy = py - GRAPH_CY - (py - GRAPH_CY - view.oy) * ratio;
      view.k = nextK;
      if (ratio > 1.01) pushViewCone(px, py, ratio);
      applyScene();
    },
    [applyScene, pushViewCone],
  );

  const loadGraph = useCallback(
    (forceReset = true) => {
      const sid = sessionId?.trim();
      if (!sid) {
        lastGraphSigRef.current = "";
        nodesRef.current = [];
        nodeMapRef.current = new Map();
        edgesRef.current = [];
        setGraph(null);
        setError(null);
        setLoading(false);
        return;
      }
      setLoading(true);
      setError(null);
      void (async () => {
        let syncError: string | null = null;
        try {
          await ensureKnowledgeAutoSync(sid, forceReset ? "graph" : "graph-poll");
        } catch (err) {
          syncError = `自动同步知识库失败：${String(err)}`;
          clientDiag("graph", `sync session=${sid} err=${String(err)}`);
        }
        try {
          const data = await knowledgeGraph({ limit: 80, sessionId: sid });
          const signature = `${data.nodes.map((node) => node.id).sort().join("|")}#${data.edges
            .map((edge) => edge.id)
            .sort()
            .join("|")}`;
          if (!forceReset && signature === lastGraphSigRef.current) {
            if (syncError && data.nodes.length === 0) setError(syncError);
            setLoading(false);
            return;
          }
          lastGraphSigRef.current = signature;
          const layout = layoutGraph(data);
          const map = new Map(layout.map((node) => [node.id, node]));
          nodesRef.current = layout;
          nodeMapRef.current = map;
          edgesRef.current = data.edges.filter((edge) => map.has(edge.src) && map.has(edge.dst));
          if (forceReset) {
            viewRef.current = { yaw: 0.52, pitch: 0.32, k: 1, ox: 0, oy: 0 };
            orbitResumeRef.current = 0;
            appliedFocusRef.current = null;
            setSelected(null);
            setTypeFilter("all");
          }
          setGraph(data);
          setError(syncError && data.nodes.length === 0 ? syncError : null);
          clientDiag(
            "graph",
            `load session=${sid} nodes=${data.nodes.length} edges=${data.edges.length} reset=${forceReset}`,
          );
        } catch (err) {
          nodesRef.current = [];
          nodeMapRef.current = new Map();
          edgesRef.current = [];
          setGraph(null);
          setError(`读取知识图谱失败：${String(err)}`);
          clientDiag("graph", `load session=${sid} err=${String(err)}`);
        } finally {
          setLoading(false);
        }
      })();
    },
    [sessionId],
  );

  useEffect(() => {
    void loadGraph(true);
  }, [loadGraph]);

  useEffect(() => {
    if (!running || !sessionId) return;
    const timer = window.setInterval(() => loadGraph(false), 6000);
    return () => window.clearInterval(timer);
  }, [running, sessionId, loadGraph]);

  useEffect(() => {
    if (!graph || !focusNodeId) return;
    if (appliedFocusRef.current === focusNodeId) return;
    const nodes = nodesRef.current;
    const lower = focusNodeId.toLowerCase();
    const target =
      nodes.find((node) => node.docId === focusNodeId || node.id === focusNodeId) ??
      nodes.find((node) => node.docId?.toLowerCase() === lower) ??
      nodes.find((node) => node.name.toLowerCase().includes(lower));
    appliedFocusRef.current = focusNodeId;
    if (target) {
      setTypeFilter("all");
      setSelected({ type: "node", id: target.id });
      showNotice(`已定位：${target.name}`);
    } else {
      showNotice("当前图谱子图中未找到该文献节点（子图仅包含高度数种子及其跳数范围）");
    }
  }, [graph, focusNodeId]);

  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(null), 2400);
    return () => window.clearTimeout(timer);
  }, [notice]);

  useEffect(() => {
    selectedNodeIdRef.current = graph && selected?.type === "node" ? selected.id : null;
    if (graph) applyFocusFlow(selectedNodeIdRef.current);
  }, [selected, graph, applyFocusFlow]);

  useEffect(() => {
    if (!graph) return;
    const svg = svgRef.current;
    if (!svg) return;
    fitViewBox();
    applyScene();
    const onResize = () => {
      fitViewBox();
      applyScene();
    };
    window.addEventListener("resize", onResize);
    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined") {
      observer = new ResizeObserver(onResize);
      observer.observe(svg);
    }
    return () => {
      window.removeEventListener("resize", onResize);
      observer?.disconnect();
    };
  }, [graph, fitViewBox, applyScene]);

  useLayoutEffect(() => {
    if (graph) applyScene();
  }, [graph, selected, typeFilter, applyScene]);

  useEffect(() => {
    if (!graph) return;
    const svg = svgRef.current;
    if (!svg) return;
    const onWheel = (ev: WheelEvent) => {
      ev.preventDefault();
      const p = toSvgPoint(svg, ev.clientX, ev.clientY);
      zoomAt(p.x, p.y, Math.exp(-ev.deltaY * 0.0013));
    };
    svg.addEventListener("wheel", onWheel, { passive: false });
    return () => svg.removeEventListener("wheel", onWheel);
  }, [graph, zoomAt]);

  useEffect(() => {
    let raf = 0;
    let last = performance.now();
    const tick = (now: number) => {
      const dt = Math.min(64, now - last);
      last = now;
      simulateNodes(dt, now);
      if (
        !draggingRef.current &&
        !selectedNodeIdRef.current &&
        now >= orbitResumeRef.current
      ) {
        viewRef.current.yaw += 0.000055 * dt;
      }
      applyScene();
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, [applyScene, simulateNodes]);

  const onPointerDown = (ev: ReactPointerEvent<SVGSVGElement>) => {
    const svg = svgRef.current;
    if (!svg) return;
    if (ev.button === 2) {
      ev.preventDefault();
      dragRef.current = { type: "orbit", lastX: ev.clientX, lastY: ev.clientY };
      movedRef.current = false;
      draggingRef.current = true;
      setOrbiting(true);
      try {
        svg.setPointerCapture(ev.pointerId);
      } catch {
        /* pointer capture 不可用时仍可拖拽 */
      }
      return;
    }
    if (ev.button !== 0) return;
    const target = ev.target as Element | null;
    const g = target?.closest?.(".kg-node") as SVGGElement | null;
    if (!g) return;
    const id = g.dataset.node;
    if (!id || !nodeMapRef.current.has(id)) return;
    ev.preventDefault();
    const p = toSvgPoint(svg, ev.clientX, ev.clientY);
    dragRef.current = {
      type: "node",
      id,
      lastX: p.x,
      lastY: p.y,
      startX: ev.clientX,
      startY: ev.clientY,
    };
    movedRef.current = false;
    draggingRef.current = true;
    try {
      svg.setPointerCapture(ev.pointerId);
    } catch {
      /* 同上 */
    }
  };

  const onPointerMove = (ev: ReactPointerEvent<SVGSVGElement>) => {
    const drag = dragRef.current;
    if (!drag) return;
    if (drag.type === "orbit") {
      const dx = ev.clientX - drag.lastX;
      const dy = ev.clientY - drag.lastY;
      if (Math.abs(dx) + Math.abs(dy) > 0.6) movedRef.current = true;
      const view = viewRef.current;
      view.yaw += dx * 0.008;
      view.pitch = Math.max(-1.12, Math.min(1.12, view.pitch + dy * 0.006));
      drag.lastX = ev.clientX;
      drag.lastY = ev.clientY;
      applyScene();
      return;
    }
    const svg = svgRef.current;
    if (!svg) return;
    const p = toSvgPoint(svg, ev.clientX, ev.clientY);
    const node = nodeMapRef.current.get(drag.id);
    if (!node) return;
    if (!movedRef.current) {
      if (Math.hypot(ev.clientX - drag.startX, ev.clientY - drag.startY) < 4) return;
      movedRef.current = true;
      const el = nodeElsRef.current.get(drag.id);
      el?.classList.add("dragging");
    }
    const view = viewRef.current;
    const scale = projectNode(node, view).s || view.k;
    const dxCam = (p.x - drag.lastX) / scale;
    const dyCam = (p.y - drag.lastY) / scale;
    const cy = Math.cos(view.yaw);
    const sy = Math.sin(view.yaw);
    const cp = Math.cos(view.pitch);
    const sp = Math.sin(view.pitch);
    const dwx = cy * dxCam + sy * sp * dyCam;
    const dwy = cp * dyCam;
    const dwz = sy * dxCam - cy * sp * dyCam;
    node.x = Math.max(18, Math.min(742, node.x + dwx));
    node.y = Math.max(18, Math.min(542, node.y + dwy));
    node.z = Math.max(-180, Math.min(180, (node.z ?? 0) + dwz));
    node.hx = node.x;
    node.hy = node.y;
    node.hz = node.z;
    node.tx = node.x;
    node.ty = node.y;
    node.tz = node.z;
    node.vx = 0;
    node.vy = 0;
    node.vz = 0;
    node.focusAnchor = false;
    drag.lastX = p.x;
    drag.lastY = p.y;
    applyScene();
  };

  const endDrag = (ev: ReactPointerEvent<SVGSVGElement>) => {
    const current = dragRef.current;
    if (!current) return;
    const svg = svgRef.current;
    if (current.type === "node") {
      const el = nodeElsRef.current.get(current.id);
      el?.classList.remove("dragging");
    }
    if (current.type === "orbit" && movedRef.current) {
      orbitResumeRef.current = performance.now() + 5000;
    }
    draggingRef.current = false;
    setOrbiting(false);
    try {
      svg?.releasePointerCapture(ev.pointerId);
    } catch {
      /* 已释放则忽略 */
    }
    dragRef.current = null;
    if (movedRef.current) {
      suppressClickRef.current = true;
      window.setTimeout(() => {
        suppressClickRef.current = false;
      }, 120);
    }
    if (current.type === "node" && !movedRef.current) {
      setSelected({ type: "node", id: current.id });
      suppressClickRef.current = true;
      window.setTimeout(() => {
        suppressClickRef.current = false;
      }, 120);
    }
  };

  const zoomCenter = (factor: number) => {
    const svg = svgRef.current;
    if (!svg) return;
    const rect = svg.getBoundingClientRect();
    const c = toSvgPoint(svg, rect.left + rect.width / 2, rect.top + rect.height / 2);
    zoomAt(c.x, c.y, factor);
  };

  const resetView = () => {
    viewRef.current = { yaw: 0.52, pitch: 0.32, k: 1, ox: 0, oy: 0 };
    orbitResumeRef.current = 0;
    applyFocusFlow(selectedNodeIdRef.current);
    applyScene();
    showNotice("已重置 3D 视角与流体编队");
  };

  const locate = () => {
    const q = searchText.trim().toLowerCase();
    if (!q) {
      showNotice("请输入实体或文献名");
      return;
    }
    const target = nodesRef.current.find(
      (node) =>
        node.name.toLowerCase().includes(q) ||
        node.sub.toLowerCase().includes(q) ||
        node.id.toLowerCase() === q ||
        (node.docId ?? "").toLowerCase() === q,
    );
    if (!target) {
      showNotice("子图中未找到匹配节点");
      return;
    }
    setTypeFilter("all");
    setSelected({ type: "node", id: target.id });
    showNotice(`已定位：${target.name}`);
  };

  const nodes = nodesRef.current;
  const edges = edgesRef.current;

  const typeCounts = useMemo(() => {
    const counts: Record<string, number> = {};
    for (const node of nodes) counts[node.nodeType] = (counts[node.nodeType] ?? 0) + 1;
    return counts;
  }, [graph]);

  const typeList = useMemo(() => {
    const list = NODE_TYPE_ORDER.filter((type) => (typeCounts[type] ?? 0) > 0);
    for (const type of Object.keys(typeCounts)) {
      if (!list.includes(type)) list.push(type);
    }
    return list;
  }, [typeCounts]);

  const labelIds = useMemo(() => {
    const list = nodesRef.current;
    if (list.length <= 30) return null;
    const sorted = [...list].sort((left, right) => {
      const paperDiff = (right.nodeType === "paper" ? 1 : 0) - (left.nodeType === "paper" ? 1 : 0);
      if (paperDiff !== 0) return paperDiff;
      return (right.degree ?? 0) - (left.degree ?? 0);
    });
    return new Set(sorted.slice(0, 18).map((node) => node.id));
  }, [graph]);

  const neighborIds = useMemo(() => {
    if (!selected) return null;
    if (selected.type === "node") {
      const set = new Set<string>([selected.id]);
      for (const edge of edges) {
        if (edge.src === selected.id) set.add(edge.dst);
        if (edge.dst === selected.id) set.add(edge.src);
      }
      return set;
    }
    const edge = edges.find((item) => item.id === selected.id);
    return edge ? new Set<string>([edge.src, edge.dst]) : null;
  }, [selected, graph]);

  const selectedNode = selected?.type === "node" ? nodeMapRef.current.get(selected.id) ?? null : null;
  const selectedEdge =
    selected?.type === "edge" ? edges.find((edge) => edge.id === selected.id) ?? null : null;

  let detail: ReactNode = null;
  if (!selected) {
    detail = (
      <>
        <h4>知识图谱子图</h4>
        <div className="sub">
          {nodes.length} 节点 · {edges.length} 条边
        </div>
        <div className="kg-detail-text">
          当前为“全部节点”视图：所有节点与关系都正常显示。点击节点或边只会用描边、光晕与加粗虚线强调关联，不会淡出或隐藏其他上下文。
        </div>
      </>
    );
  } else if (selectedNode) {
    const rels = edges.filter((edge) => edge.src === selectedNode.id || edge.dst === selectedNode.id);
    const meta = parseMeta(selectedNode.metaJson);
    const metaText = meta
      ? Object.entries(meta)
          .filter(([, value]) => value !== null && value !== undefined && value !== "")
          .map(([key, value]) => `${key}: ${String(value)}`)
          .join(" · ")
      : "";
    detail = (
      <>
        <h4>{selectedNode.name}</h4>
        <div className="sub">
          {nodeLabel(selectedNode.nodeType)} · {selectedNode.sub}
        </div>
        {metaText && <div className="kg-detail-text kg-meta-line">{metaText}</div>}
        <div className="kg-detail-text">
          从已入库文献抽取的图谱节点，按 type + 规范化名称合并；度数 {selectedNode.degree}。
        </div>
        <div className="kg-detail-sub">关联边（{rels.length}）</div>
        {rels.length === 0 && <div className="rp-empty">该节点暂无关联边。</div>}
        {rels.map((edge) => {
          const otherId = edge.src === selectedNode.id ? edge.dst : edge.src;
          const other = nodeMapRef.current.get(otherId);
          return (
            <button
              type="button"
              className="kg-edge-item"
              key={edge.id}
              onClick={() => setSelected({ type: "edge", id: edge.id })}
            >
              <b>{edge.relType}</b> → {other?.name ?? otherId}{" "}
              <span className="kg-edge-meta">
                w={edge.weight} · source={edge.source}
                {edge.evidenceChunkId ? " · 有证据" : ""}
              </span>
            </button>
          );
        })}
        {selectedNode.docId && (
          <button
            type="button"
            className="rp-chip-btn kg-open-btn"
            onClick={() => onOpenKnowledge(selectedNode.docId)}
          >
            在知识库打开文档 ↗
          </button>
        )}
      </>
    );
  } else if (selectedEdge) {
    const a = nodeMapRef.current.get(selectedEdge.src);
    const b = nodeMapRef.current.get(selectedEdge.dst);
    const docId =
      selectedEdge.evidenceChunkId?.split("#")[0] ?? a?.docId ?? b?.docId ?? null;
    detail = (
      <>
        <h4>{selectedEdge.relType}</h4>
        <div className="sub">
          {a?.name ?? selectedEdge.src} → {b?.name ?? selectedEdge.dst} · weight {selectedEdge.weight} ·
          source={selectedEdge.source}
        </div>
        {selectedEdge.evidenceChunkId ? (
          <>
            <div className="kg-detail-text kg-faint">
              evidence_chunk_id：{selectedEdge.evidenceChunkId}
            </div>
            {selectedEdge.evidenceText ? (
              <div className="kg-evidence">{selectedEdge.evidenceText}</div>
            ) : (
              <div className="rp-empty">证据文本不可用（证据块可能已被移除）。</div>
            )}
            {docId && (
              <button
                type="button"
                className="rp-chip-btn kg-open-btn"
                onClick={() => onOpenKnowledge(docId, selectedEdge.evidenceChunkId)}
              >
                跳转原文块 ↗
              </button>
            )}
          </>
        ) : (
          <div className="rp-empty">元数据关系（无原文证据块）</div>
        )}
      </>
    );
  }

  return (
    <div className="rp-view kg-root">
      <div className="rp-view-head">
        <div className="rp-crumb">
          <button type="button" onClick={onBackToChat}>
            科研助手
          </button>
          <span>/</span>
          <b>知识图谱</b>
        </div>
        <div className="rp-actions">
          <span className="rp-pill">
            {graph ? `子图 · ${graph.nodes.length} 节点 / ${graph.edges.length} 边` : loading ? "加载中…" : "无数据"}
          </span>
          <button type="button" className="rp-chip-btn" onClick={() => onOpenKnowledge(null)}>
            切到知识库
          </button>
        </div>
      </div>
      <div className="rp-scroll">
        {!sessionId ? (
          <div className="rp-card">
            <div className="rp-empty">
              请先在左侧选择或新建一个会话，知识图谱只展示当前选中会话的文献与概念。
            </div>
          </div>
        ) : loading && !graph ? (
          <div className="rp-card">
            <div className="rp-empty">加载知识图谱…</div>
          </div>
        ) : error ? (
          <div className="rp-card">
            <div className="kb-action err">
              {error}{" "}
              <button type="button" className="rp-chip-btn" onClick={() => loadGraph(true)}>
                重试
              </button>
            </div>
          </div>
        ) : graph && graph.nodes.length === 0 ? (
          <div className="rp-card kg-empty">
            <div className="rp-card-head">
              <h3>知识图谱为空</h3>
            </div>
            <div className="rp-empty">
              知识库尚未抽取任何节点与关系。先到科研面板同步科研库或取回全文，抽取后会自动生成图谱节点与边。
            </div>
            <button type="button" className="rp-btn" onClick={() => onOpenKnowledge(null)}>
              去科研面板
            </button>
          </div>
        ) : graph ? (
          <div className="kg-wrap">
            <div className="kg-main">
              <div className="kg-toolbar rp-card">
                <div className="kg-toolbar-row">
                  <span className="kg-label">筛选</span>
                  <div className="kg-filter-list">
                    <button
                      type="button"
                      className={`kg-filter ${typeFilter === "all" ? "on" : ""}`}
                      onClick={() => {
                        setTypeFilter("all");
                        setSelected(null);
                      }}
                    >
                      <span>全部节点</span>
                      <span className="n">{nodes.length}</span>
                    </button>
                    {typeList.map((type) => (
                      <button
                        type="button"
                        key={type}
                        className={`kg-filter ${typeFilter === type ? "on" : ""}`}
                        onClick={() => {
                          setTypeFilter(type);
                          setSelected(null);
                        }}
                      >
                        <i className="kg-swatch" style={{ background: nodeColor(type) }} />
                        <span>{nodeLabel(type)}</span>
                        <span className="n">{typeCounts[type] ?? 0}</span>
                      </button>
                    ))}
                  </div>
                  <div className="kg-rel-legend">
                    {REL_LEGEND.map(([color, text]) => (
                      <span key={text}>
                        <i className="kg-swatch" style={{ background: color }} />
                        {text}
                      </span>
                    ))}
                  </div>
                </div>
                <div className="kg-note">
                  当前只展示所选会话的子图（1～3 跳、节点上限 80，概念按文档内频次精选）。滚轮缩放会触发视野锥体碰撞，把焦点附近挡视野的节点向外拨开；点击任意节点会像抓阄一样把它送到眼前，并带动周围节点流体式重排，连线实时跟随不断开。
                </div>
              </div>
              <div className={`kg-canvas ${orbiting ? "orbiting" : ""}`}>
                <div className="kg-search">
                  <input
                    value={searchText}
                    placeholder="搜索实体/文献名定位…"
                    onChange={(e) => setSearchText(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") locate();
                    }}
                  />
                  <button type="button" className="rp-chip-btn" onClick={locate}>
                    定位
                  </button>
                </div>
                <div className="kg-controls">
                  <button type="button" title="缩小" onClick={() => zoomCenter(1 / 1.22)}>
                    −
                  </button>
                  <span ref={zoomLabelRef}>100%</span>
                  <button type="button" title="放大" onClick={() => zoomCenter(1.22)}>
                    ＋
                  </button>
                  <button type="button" title="重置视角" onClick={resetView}>
                    ⟲
                  </button>
                </div>
                <div ref={conePulseRef} className="kg-view-cone" aria-hidden="true" />
                <svg
                  ref={svgRef}
                  className="kg-svg"
                  viewBox="0 0 760 560"
                  onPointerDown={onPointerDown}
                  onPointerMove={onPointerMove}
                  onPointerUp={endDrag}
                  onPointerCancel={endDrag}
                  onContextMenu={(e) => e.preventDefault()}
                >
                  <g>
                    {(["xy", "xz", "yz"] as const).map((ring) => (
                      <polyline
                        key={ring}
                        data-ring={ring}
                        className="kg-guide"
                        ref={(el) => {
                          if (el) guideElsRef.current.set(ring, el);
                          else guideElsRef.current.delete(ring);
                        }}
                      />
                    ))}
                  </g>
                  <g>
                    {edges.map((edge) => {
                      const a = nodeMapRef.current.get(edge.src);
                      const b = nodeMapRef.current.get(edge.dst);
                      const dim =
                        typeFilter !== "all" &&
                        (!a || !b || a.nodeType !== typeFilter || b.nodeType !== typeFilter);
                      const hi =
                        !!selected &&
                        ((selected.type === "node" &&
                          (edge.src === selected.id || edge.dst === selected.id)) ||
                          (selected.type === "edge" && edge.id === selected.id));
                      return (
                        <line
                          key={edge.id}
                          data-edge={edge.id}
                          className={`kg-edge${dim ? " dim" : ""}${hi ? " hi" : ""}`}
                          ref={(el) => {
                            if (el) edgeElsRef.current.set(edge.id, el);
                            else edgeElsRef.current.delete(edge.id);
                          }}
                          onClick={(e) => {
                            if (suppressClickRef.current) return;
                            e.stopPropagation();
                            setSelected({ type: "edge", id: edge.id });
                          }}
                        />
                      );
                    })}
                    {nodes.map((node) => {
                      const dim = typeFilter !== "all" && node.nodeType !== typeFilter;
                      const isSel = selected?.type === "node" && selected.id === node.id;
                      const isRel =
                        !!selected &&
                        ((selected.type === "node" &&
                          (neighborIds?.has(node.id) ?? false) &&
                          !isSel) ||
                          (selected.type === "edge" && (neighborIds?.has(node.id) ?? false)));
                      const stroke = isSel ? "#16251f" : isRel ? nodeColor(node.nodeType) : "#fff";
                      const sw = isSel ? 2.8 : isRel ? 2.4 : 1.5;
                      const label = node.name.length > 18 ? `${node.name.slice(0, 17)}…` : node.name;
                      const showLabel =
                        !labelIds ||
                        labelIds.has(node.id) ||
                        isSel ||
                        isRel ||
                        (typeFilter !== "all" && node.nodeType === typeFilter);
                      return (
                        <g
                          key={node.id}
                          data-node={node.id}
                          className={`kg-node${dim ? " dim" : ""}${isSel ? " sel" : ""}${isRel ? " rel" : ""}`}
                          ref={(el) => {
                            if (el) nodeElsRef.current.set(node.id, el);
                            else nodeElsRef.current.delete(node.id);
                          }}
                        >
                          <circle
                            fill={nodeColor(node.nodeType)}
                            stroke={stroke}
                            strokeWidth={sw}
                          />
                          {showLabel && (
                            <text textAnchor="middle" style={{ fontWeight: isSel ? 700 : 500 }}>
                              {label}
                            </text>
                          )}
                        </g>
                      );
                    })}
                  </g>
                </svg>
                <div className="kg-legend-dots">
                  {typeList.map((type) => (
                    <span key={type}>
                      <i className="kg-swatch" style={{ background: nodeColor(type) }} />
                      {nodeLabel(type)}
                    </span>
                  ))}
                  <span className="kg-faint">· 滚轮缩放自动拨开遮挡 · 点击节点抓阄到眼前 · 左键拖节点 · 右键 3D 旋转</span>
                </div>
              </div>
            </div>
            <div className="kg-detail">{detail}</div>
          </div>
        ) : null}
      </div>
      {notice && <div className="kg-toast">{notice}</div>}
    </div>
  );
}
