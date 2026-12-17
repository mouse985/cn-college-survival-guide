import { useEffect, useRef, useState } from "react";
import L from "leaflet";
import "leaflet/dist/leaflet.css";
import type { CampusRunPoint } from "../types";
import { getItem, removeItem, setItem } from "../qqstore";
import { addBaseTiles } from "../mapTiles";
import {
  campusRunStatus,
  locateSelf,
  pauseCampusRun,
  resumeCampusRun,
  startCampusRun,
  stopLocationSync,
} from "../api";

interface Props {
  onBack: () => void;
}

/** localStorage 键：路线 + 配速定义域（重进页面保留上次配置） */
const STORE_KEY = "campusRun";

interface StoredRoute {
  points: CampusRunPoint[];
  minSpeed: number;
  maxSpeed: number;
}

const DEFAULT_CENTER = { lat: 43.88, lng: 125.32 };
const DEFAULT_MIN = 2.0;
const DEFAULT_MAX = 3.2;

function loadRoute(): StoredRoute {
  try {
    const raw = getItem(STORE_KEY);
    if (raw === null) {
      return { points: [], minSpeed: DEFAULT_MIN, maxSpeed: DEFAULT_MAX };
    }
    const parsed = JSON.parse(raw) as Partial<StoredRoute>;
    return {
      points: Array.isArray(parsed.points) ? parsed.points : [],
      minSpeed:
        typeof parsed.minSpeed === "number" ? parsed.minSpeed : DEFAULT_MIN,
      maxSpeed:
        typeof parsed.maxSpeed === "number" ? parsed.maxSpeed : DEFAULT_MAX,
    };
  } catch {
    // 存储里是脏数据（手改/版本变更）：直接丢弃，不要带着坏路线启动服务
    removeItem(STORE_KEY);
    return { points: [], minSpeed: DEFAULT_MIN, maxSpeed: DEFAULT_MAX };
  }
}

/** 球面两点距离（haversine，米），与 Kotlin 侧同一套公式 */
function distance(a: CampusRunPoint, b: CampusRunPoint): number {
  const r = 6371000;
  const p1 = (a.lat * Math.PI) / 180;
  const p2 = (b.lat * Math.PI) / 180;
  const dp = p2 - p1;
  const dl = ((b.lng - a.lng) * Math.PI) / 180;
  const h =
    Math.sin(dp / 2) * Math.sin(dp / 2) +
    Math.cos(p1) * Math.cos(p2) * Math.sin(dl / 2) * Math.sin(dl / 2);
  return 2 * r * Math.asin(Math.sqrt(h));
}

/** 折点序号标记：第 0 个显示「起」，其余显示序号 */
function waypointIcon(label: string): L.DivIcon {
  return L.divIcon({
    className: "cr-wp",
    html: `<span>${label}</span>`,
    iconSize: [22, 22],
    iconAnchor: [11, 11],
  });
}

/** 模拟点：呼吸光点（与设计稿的 dot-run 一致） */
const RUNNER_ICON = L.divIcon({
  className: "cr-runner-pin",
  html: '<div class="cr-runner"><i></i></div>',
  iconSize: [18, 18],
  iconAnchor: [9, 9],
});

/** 我的真实位置：青瓷色圆点，用来对照路线画在哪 */
const ME_ICON = L.divIcon({
  className: "cr-me",
  html: "<span></span>",
  iconSize: [18, 18],
  iconAnchor: [9, 9],
});

/**
 * 校园跑 · 动态定位模拟。
 *
 * 分工刻意是「前端只画路线，原生负责推进」：
 * 模拟点每 100ms 的位移由 Kotlin 前台服务在后台算，切到别的跑步 App
 * 后 WebView 会被系统冻结，前端定时器一秒都跑不了；这里的 400ms 轮询
 * 只负责把原生状态搬回 HUD 上显示。
 */
export default function CampusRun({ onBack }: Props) {
  const saved = useRef(loadRoute()).current;

  const containerRef = useRef<HTMLDivElement | null>(null);
  const mapRef = useRef<L.Map | null>(null);
  const lineRef = useRef<L.Polyline | null>(null);
  const runnerRef = useRef<L.Marker | null>(null);
  const meRef = useRef<L.Marker | null>(null);
  const pointMarkersRef = useRef<L.Marker[]>([]);
  const pointsRef = useRef<CampusRunPoint[]>(saved.points);
  const phaseRef = useRef<"edit" | "running" | "paused">("edit");
  const followRef = useRef(true);

  const [points, setPoints] = useState<CampusRunPoint[]>(saved.points);
  const [minSpeed, setMinSpeed] = useState(String(saved.minSpeed));
  const [maxSpeed, setMaxSpeed] = useState(String(saved.maxSpeed));
  const [phase, setPhase] = useState<"edit" | "running" | "paused">("edit");
  const [speed, setSpeed] = useState(0);
  const [traveled, setTraveled] = useState(0);
  const [total, setTotal] = useState(0);
  const [lap, setLap] = useState(0);
  const [follow, setFollow] = useState(true);
  /**
   * 后台注入服务刚被系统回收、闹钟还没把它拉回来的窗口期。
   * 此时 running=false 但会话 enabled=true：绝不能把界面踢回编辑态，
   * 否则用户会以为得重新点开始，而实际上 20 秒内会自动接上。
   */
  const [recovering, setRecovering] = useState(false);
  const [busy, setBusy] = useState(false);
  const [locating, setLocating] = useState(false);
  const [error, setError] = useState<string | null>(null);

  phaseRef.current = phase;
  followRef.current = follow;

  // 地图只建一次；点击打点在编辑态才生效
  useEffect(() => {
    if (containerRef.current === null) return;
    const map = L.map(containerRef.current, {
      center: [DEFAULT_CENTER.lat, DEFAULT_CENTER.lng],
      zoom: 16,
      zoomControl: false,
    });
    mapRef.current = map;
    addBaseTiles(map);

    map.on("click", (e: L.LeafletMouseEvent) => {
      // 运行中误触会悄悄改掉路线，直接忽略
      if (phaseRef.current !== "edit") return;
      setPoints((prev) => [...prev, { lat: e.latlng.lat, lng: e.latlng.lng }]);
    });

    // 上次的路线重新套进视野（只在进入页面时做一次，打点过程中不跟着缩放）
    if (pointsRef.current.length >= 2) {
      map.fitBounds(
        L.latLngBounds(pointsRef.current.map((p) => [p.lat, p.lng])),
        { padding: [56, 56] },
      );
    }
    return () => {
      map.remove();
      mapRef.current = null;
      lineRef.current = null;
      runnerRef.current = null;
      pointMarkersRef.current = [];
    };
  }, []);

  // 折线 / 折点 / 总长随 points 重绘
  useEffect(() => {
    pointsRef.current = points;
    const map = mapRef.current;
    if (map !== null) {
      if (lineRef.current !== null) map.removeLayer(lineRef.current);
      lineRef.current = null;
      pointMarkersRef.current.forEach((m) => map.removeLayer(m));
      pointMarkersRef.current = [];

      if (points.length > 0) {
        lineRef.current = L.polyline(
          points.map((p) => [p.lat, p.lng]),
          {
            color: "#3ddc97",
            weight: 4,
            opacity: 0.95,
            lineJoin: "round",
            lineCap: "round",
          },
        ).addTo(map);
        pointMarkersRef.current = points.map((p, i) =>
          L.marker([p.lat, p.lng], {
            icon: waypointIcon(i === 0 ? "起" : String(i + 1)),
          }).addTo(map),
        );
      }
    }
    let sum = 0;
    for (let i = 1; i < points.length; i += 1) {
      sum += distance(points[i - 1], points[i]);
    }
    setTotal(sum);
  }, [points]);

  // 配置持久化：重进页面不用重新打点
  useEffect(() => {
    setItem(
      STORE_KEY,
      JSON.stringify({
        points,
        minSpeed: Number(minSpeed),
        maxSpeed: Number(maxSpeed),
      }),
    );
  }, [points, minSpeed, maxSpeed]);

  const active = phase !== "edit";

  // 运行中轮询原生状态。服务被系统回收时不能立刻落回编辑态：
  // 会话 enabled=true 表示闹钟正在复活它，界面留在 HUD 显示「恢复中」；
  // 只有会话真的被清掉（用户停止 / 60 秒复活失败）才回编辑态。
  useEffect(() => {
    if (!active) return;
    let alive = true;
    let timer = 0;
    const tick = async () => {
      try {
        const s = await campusRunStatus();
        if (!alive) return;
        if (!s.running) {
          if (s.enabled) {
            setRecovering(true);
            setSpeed(0);
          } else {
            setRecovering(false);
            setPhase("edit");
            setSpeed(0);
            setError("模拟服务已被系统停止（应用被清理或进程被回收），请重新开始");
          }
        } else {
          setRecovering(false);
          setPhase(s.paused ? "paused" : "running");
          setSpeed(s.speed);
          setTraveled(s.traveled);
          setTotal(s.total);
          setLap(s.lap);
          const map = mapRef.current;
          if (map !== null) {
            if (runnerRef.current === null) {
              runnerRef.current = L.marker([s.lat, s.lng], {
                icon: RUNNER_ICON,
                zIndexOffset: 500,
              }).addTo(map);
            } else {
              runnerRef.current.setLatLng([s.lat, s.lng]);
            }
            if (followRef.current) {
              map.panTo([s.lat, s.lng], { animate: true, duration: 0.4 });
            }
          }
        }
        if (s.lastError !== null) setError(`位置同步失败：${s.lastError}`);
      } catch (e) {
        if (alive) setError(String(e));
      }
      if (alive) timer = window.setTimeout(() => void tick(), 400);
    };
    void tick();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [active]);

  // 进页面时恢复后台仍在跑的模拟（杀进程重开也能接上）
  useEffect(() => {
    campusRunStatus()
      .then((s) => {
        if (s.running) {
          setPhase(s.paused ? "paused" : "running");
          setSpeed(s.speed);
          setTraveled(s.traveled);
          setTotal(s.total);
          setLap(s.lap);
          return;
        }
        // 服务刚被回收、闹钟尚未复活：直接进 HUD 的「恢复中」，
        // 不闪一下编辑页（那样用户会以为得重新点开始）
        if (s.enabled) {
          setPhase("running");
          setRecovering(true);
        }
      })
      .catch((e) => setError(String(e)));
  }, []);

  const undo = () => setPoints((prev) => prev.slice(0, -1));
  const clear = () => setPoints([]);

  /**
   * 找到我的位置：取一次真实定位，把地图飞过去并落一个标记。
   *
   * 这里不能复用运行中的模拟坐标——编辑态本来就没有模拟点在跑，
   * 而且用户此刻要的是「我人在哪」，用来判断路线该画在哪一侧。
   * locate_self 在 Rust 侧已经做过 GCJ02 转换，拿到的坐标可直接喂给高德瓦片。
   */
  const locate = async () => {
    setError(null);
    const map = mapRef.current;
    if (map === null) return;
    setLocating(true);
    try {
      const p = await locateSelf();
      if (meRef.current === null) {
        meRef.current = L.marker([p.lat, p.lng], {
          icon: ME_ICON,
          interactive: false,
          keyboard: false,
        }).addTo(map);
      } else {
        meRef.current.setLatLng([p.lat, p.lng]);
      }
      map.flyTo([p.lat, p.lng], Math.max(map.getZoom(), 17), { duration: 0.6 });
    } catch (e) {
      setError(String(e));
    } finally {
      setLocating(false);
    }
  };

  const start = async () => {
    setError(null);
    const lo = Number(minSpeed);
    const hi = Number(maxSpeed);
    if (points.length < 2) {
      setError("至少需要 2 个折点才能开始模拟");
      return;
    }
    if (!Number.isFinite(lo) || lo <= 0) {
      setError("配速定义域下界必须是大于 0 的数字（m/s）");
      return;
    }
    if (!Number.isFinite(hi) || hi < lo) {
      setError("配速定义域上界不得小于下界");
      return;
    }
    if (!Number.isFinite(total) || total < 1) {
      setError("路线总长不足 1 米，请拉开折点重新绘制");
      return;
    }
    setBusy(true);
    try {
      await startCampusRun(points, lo, hi);
      setSpeed((lo + hi) / 2);
      setTraveled(0);
      setLap(0);
      setPhase("running");
      mapRef.current?.panTo([points[0].lat, points[0].lng]);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const togglePause = async () => {
    setError(null);
    setBusy(true);
    try {
      if (phase === "paused") {
        await resumeCampusRun();
        setPhase("running");
      } else {
        await pauseCampusRun();
        setPhase("paused");
        setSpeed(0);
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  /** 停止：命令返回即代表注入已撤（与位置签到同一套语义） */
  const stop = async () => {
    setError(null);
    setBusy(true);
    try {
      await stopLocationSync();
    } catch (e) {
      setError(String(e));
    } finally {
      setPhase("edit");
      setRecovering(false);
      setSpeed(0);
      setTraveled(0);
      setLap(0);
      setBusy(false);
      const map = mapRef.current;
      if (map !== null && runnerRef.current !== null) {
        map.removeLayer(runnerRef.current);
        runnerRef.current = null;
      }
    }
  };

  // 配速（min/km）：速度 0 时没有意义，显示破折号
  const paceText = (() => {
    if (speed <= 0.05) return "—";
    const sec = Math.round(1000 / speed);
    return `${Math.floor(sec / 60)}'${String(sec % 60).padStart(2, "0")}"`;
  })();
  const pct = total > 0 ? Math.min(100, (traveled / total) * 100) : 0;

  return (
    <div className="cr-overlay">
      <div ref={containerRef} className="cr-canvas" />

      <div className="cr-topbar">
        <button className="cr-back" onClick={onBack} aria-label="返回">
          ‹
        </button>
        <div className="cr-title">
          校园跑
          <small>
            {phase === "edit"
              ? points.length === 0
                ? "点击地图绘制路线"
                : `${points.length} 个折点 · ${(total / 1000).toFixed(2)} km`
              : `第 ${lap + 1} 圈 · 总长 ${(total / 1000).toFixed(2)} km`}
          </small>
        </div>
        <div className={`cr-live ${recovering ? "recovering" : phase}`}>
          <i />
          {recovering
            ? "恢复中"
            : phase === "edit"
              ? "未开始"
              : phase === "paused"
                ? "已暂停"
                : "模拟中"}
        </div>
      </div>

      {phase === "edit" && (
        <button
          className="cr-locate"
          onClick={locate}
          disabled={locating}
          aria-label="定位到我的位置"
        >
          <span className="cr-locate-dot" />
          {locating ? "定位中…" : "我的位置"}
        </button>
      )}

      {error !== null && (
        <div className="cr-error">
          <span>{error}</span>
          <button className="link" onClick={() => setError(null)}>
            知道了
          </button>
        </div>
      )}

      {phase === "edit" ? (
        <div className="cr-panel">
          <div className="cr-panel-head">
            <span>
              路线 <b>{points.length}</b> 折点 · 总长{" "}
              <b>{(total / 1000).toFixed(2)} km</b>
            </span>
            <div className="cr-panel-actions">
              <button onClick={undo} disabled={points.length === 0}>
                撤销
              </button>
              <button onClick={clear} disabled={points.length === 0}>
                清空
              </button>
            </div>
          </div>
          <p className="cr-hint">
            点击地图依次打点，形成折线；模拟点会沿折线循环移动
          </p>
          <div className="cr-speed">
            <span className="cr-speed-label">配速定义域</span>
            <input
              type="number"
              inputMode="decimal"
              step="0.1"
              min="0"
              value={minSpeed}
              onChange={(e) => setMinSpeed(e.target.value)}
              aria-label="配速下界"
            />
            <span className="cr-dash">–</span>
            <input
              type="number"
              inputMode="decimal"
              step="0.1"
              min="0"
              value={maxSpeed}
              onChange={(e) => setMaxSpeed(e.target.value)}
              aria-label="配速上界"
            />
            <span className="cr-unit">m/s</span>
          </div>
          <button className="cr-start" onClick={start} disabled={busy}>
            {busy ? "启动中…" : "开始模拟"}
          </button>
        </div>
      ) : (
        <>
          <div className="cr-hud">
            <div className="cr-hud-k">当前速度</div>
            <div className="cr-hud-v">
              <b>{speed.toFixed(2)}</b>
              <span>m/s</span>
            </div>
            <div className="cr-hud-row">
              <div>
                配速<b>{paceText}</b>
              </div>
              <div>
                已跑<b>{(traveled / 1000).toFixed(2)} km</b>
              </div>
            </div>
          </div>

          <div className="cr-range">
            <b>
              {Number(minSpeed).toFixed(1)} – {Number(maxSpeed).toFixed(1)}
            </b>
            <i />
            m/s
          </div>

          <div className="cr-lap">
            {recovering ? (
              <>后台进程被系统回收，正在自动恢复…</>
            ) : (
              <>
                循环 · 已完成 <b>{lap}</b> 圈
              </>
            )}
          </div>

          <div className="cr-side">
            <button
              className={`cr-fab${follow ? " on" : ""}`}
              onClick={() => setFollow((v) => !v)}
            >
              跟随<small>{follow ? "开" : "关"}</small>
            </button>
            <button className="cr-fab stop" onClick={stop} disabled={busy}>
              停止
            </button>
          </div>

          <button
            className={`cr-big ${phase}`}
            onClick={togglePause}
            disabled={busy || recovering}
            aria-label={phase === "paused" ? "继续模拟" : "暂停模拟"}
          >
            <span className="glyph">{phase === "paused" ? "▶" : "❚❚"}</span>
            <span className="cap">
              {phase === "paused" ? "继续模拟" : "暂停"}
            </span>
          </button>

          <div className="cr-strip">
            <i style={{ width: `${pct}%` }} />
          </div>
        </>
      )}
    </div>
  );
}
