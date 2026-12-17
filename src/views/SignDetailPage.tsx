import { useEffect, useRef, useState } from "react";
import L from "leaflet";
import "leaflet/dist/leaflet.css";
import { addBaseTiles } from "../mapTiles";
import { getItem, removeItem, setItem } from "../qqstore";
import type { DirectSignOutcome, GestureActivity, LocationActivity, ManualPoint } from "../types";
import {
  isAndroidClient,
  mockLocationStatus,
  signLocationDirect,
  startLocationSync,
  startManualLocationSync,
  stopLocationSync,
  toGCJ02,
} from "../api";
import GesturePad, { parseGestureCode } from "../components/GesturePad";
import { pushBackHandler } from "../backNav";
import MapPicker from "./MapPicker";

/** localStorage 持久化键：手动选点（与签到台共用同一份，重启保留） */
const MANUAL_KEY = "manualPoint";

interface Props {
  /** 当前账号：网络直发要用它取会话（本页的扫描数据是上层带下来的，不需要 uid） */
  uid: string;
  courseName: string;
  activity: LocationActivity | GestureActivity;
  onBack: () => void;
}

/** 位置活动带 lat/lng，手势活动只有 sign_code */
function isLocation(a: LocationActivity | GestureActivity): a is LocationActivity {
  return "lat" in a;
}

/** 教师位置图钉：红色水滴 + 「师」字 */
const TEACHER_ICON = L.divIcon({
  className: "map-pin",
  html: '<div class="teacher-pin"><span>师</span></div>',
  iconSize: [30, 30],
  iconAnchor: [15, 30],
});

/** 手动选点图钉：绿底白边圆点 */
const MANUAL_ICON = L.divIcon({
  className: "map-pin",
  html: '<div class="self-dot"></div>',
  iconSize: [22, 22],
  iconAnchor: [11, 11],
});

/**
 * 签到详情页：单个签到活动的操作台。
 *
 * 数据全部由课程扫描那一层带下来（activity prop），本页**不发任何扫描请求**。
 * 位置签到有两条互不影响的投递路径：
 *
 * 1. 位置同步：把坐标写进系统定位，由学习通 App 自己提交（安卓走 test provider，
 *    报文里会带 `Location.isMock`，平台可能据此提示「疑似虚拟定位」）；
 * 2. 网络直发：青签直接把坐标拼进签到报文发出去，完全不碰系统定位。
 *
 * 手势签到只负责九宫格连线，提交仍在学习通里做。
 */
export default function SignDetailPage({ uid, courseName, activity, onBack }: Props) {
  const location = isLocation(activity) ? activity : null;

  /** 0,0 是后端 LocationUnknown 的哨兵值，不是真实教师位置 */
  const teacherPointValid =
    location !== null &&
    Number.isFinite(location.lat) &&
    Number.isFinite(location.lng) &&
    !(location.lat === 0 && location.lng === 0);

  const [error, setError] = useState<string | null>(null);
  /** 教师坐标的 GCJ02 版本：地图瓦片与界面都要求 GCJ02 */
  const [gcj, setGcj] = useState<{ lat: number; lng: number } | null>(null);

  // ---------- 位置同步状态 ----------
  const [mocking, setMocking] = useState(false);
  const [mockPoint, setMockPoint] = useState<{ lat: number; lng: number } | null>(null);
  const [manual, setManual] = useState<ManualPoint | null>(() => {
    try {
      const raw = getItem(MANUAL_KEY);
      return raw === null ? null : (JSON.parse(raw) as ManualPoint);
    } catch {
      // 存储里是脏数据（手改 / 版本变更），当作未选点处理
      removeItem(MANUAL_KEY);
      return null;
    }
  });
  const [showMap, setShowMap] = useState(false);
  /**
   * 本次选点是不是「为了开同步」。
   *
   * 没有教师位置时，点开关会直接打开选点页；用户确认后要立刻开始注入，
   * 而不是只把点存下来再让他点第二次开关。
   */
  const pendingStart = useRef(false);

  // ---------- 网络直发状态 ----------
  /** 直发请求进行中：防连点（连发会被服务端判「操作太频繁」） */
  const [directing, setDirecting] = useState(false);
  /** 上一次直发的结果：成功/失败原文与逐条签名尝试都留在页面上 */
  const [direct, setDirect] = useState<DirectSignOutcome | null>(null);

  // 地图相关引用：地图只建一次，选点变化只移动图钉
  const mapBoxRef = useRef<HTMLDivElement | null>(null);
  const mapRef = useRef<L.Map | null>(null);
  const manualMarkerRef = useRef<L.Marker | null>(null);

  // 返回键：先退本页，回到签到活动页
  useEffect(() => pushBackHandler(onBack), [onBack]);

  // 地图选点是覆盖层：返回键先关它，而不是退出本页
  useEffect(() => {
    if (!showMap) return;
    return pushBackHandler(() => setShowMap(false));
  }, [showMap]);

  // 教师位置换成 GCJ02 后才能上图
  useEffect(() => {
    if (location === null || !teacherPointValid) {
      setGcj(null);
      return;
    }
    let alive = true;
    toGCJ02(location.lat, location.lng)
      .then((g) => {
        if (alive) setGcj(g);
      })
      .catch((e) => {
        if (alive) setError(String(e));
      });
    return () => {
      alive = false;
    };
  }, [location, teacherPointValid]);

  // 进入页面恢复 mock 真实状态（服务可能仍在后台注入）
  useEffect(() => {
    mockLocationStatus()
      .then(async (s) => {
        setMocking(s.mocking);
        // 插件回传的是注入进系统 provider 的 WGS84，展示前换回 GCJ02
        if (s.mocking) setMockPoint(await toGCJ02(s.lat, s.lng));
      })
      .catch((e) => setError(String(e)));
  }, []);

  // 注入中每 3 秒巡检：服务被系统回收 / 推送报错都要让用户看到，
  // 不能出现「开关还亮着、实际早已停止注入」的假象
  useEffect(() => {
    if (!mocking) return;
    const timer = setInterval(() => {
      mockLocationStatus()
        .then((s) => {
          if (!s.mocking) {
            setMocking(false);
            setMockPoint(null);
            setError("位置同步服务已被系统停止（应用被清理或进程被回收），请重新开启");
          } else if (s.lastError !== null) {
            setError(`位置同步失败：${s.lastError}`);
          }
        })
        .catch((e) => setError(String(e)));
    }, 3000);
    return () => clearInterval(timer);
  }, [mocking]);

  // 建图：教师位置为圆心，按扫描到的误差半径画一个可信圈
  useEffect(() => {
    if (location === null || gcj === null || mapBoxRef.current === null) return;
    const map = L.map(mapBoxRef.current, {
      center: [gcj.lat, gcj.lng],
      zoom: 16,
      zoomControl: false,
      attributionControl: false,
    });
    addBaseTiles(map);
    L.marker([gcj.lat, gcj.lng], { icon: TEACHER_ICON }).addTo(map);
    L.circle([gcj.lat, gcj.lng], {
      radius: Math.max(location.accuracy, 10),
      color: "#3ddc97",
      weight: 1,
      fillColor: "#3ddc97",
      fillOpacity: 0.08,
    }).addTo(map);
    mapRef.current = map;
    return () => {
      map.remove();
      mapRef.current = null;
      manualMarkerRef.current = null;
    };
  }, [location, gcj]);

  // 手动选点：地图上换一个图钉
  useEffect(() => {
    const map = mapRef.current;
    if (map === null) return;
    if (manualMarkerRef.current !== null) {
      manualMarkerRef.current.remove();
      manualMarkerRef.current = null;
    }
    if (manual !== null) {
      manualMarkerRef.current = L.marker([manual.lat, manual.lng], {
        icon: MANUAL_ICON,
      }).addTo(map);
    }
  }, [manual, gcj]);

  // ---------- 位置同步操作 ----------
  const sourceName = manual !== null ? "手动位置" : "教师位置";
  // Android 写系统定位；桌面端只覆盖青签内置浏览器，文案必须如实区分
  const android = isAndroidClient();

  /**
   * 关闭位置同步。
   *
   * 服务端顺序是「先停注入 → 撤销 test provider → 撤完才回复」，
   * 所以只要命令返回（无论成功还是带着回收失败的错误），注入一定已经停了：
   * 开关必须落到「关」，清理失败只作为错误提示，不能与后台真实状态相反。
   */
  const stopSync = async () => {
    try {
      await stopLocationSync();
    } catch (e) {
      setError(String(e));
    } finally {
      setMocking(false);
      setMockPoint(null);
    }
  };

  const toggle = async () => {
    setError(null);
    if (mocking) {
      await stopSync();
      return;
    }
    try {
      if (manual !== null) {
        await startManualLocationSync(manual.lat, manual.lng);
        setMocking(true);
        setMockPoint({ lat: manual.lat, lng: manual.lng });
      } else if (location !== null && teacherPointValid) {
        await startLocationSync(location.active_id);
        setMocking(true);
        setMockPoint(gcj);
      } else {
        // 没有教师位置、也没手动选点：直接进选点页，确认后立刻开启同步
        pendingStart.current = true;
        setShowMap(true);
      }
    } catch (e) {
      setError(String(e));
    }
  };

  /** 地图选点确认：保存并持久化；注入进行中或本次为开同步而选点则立即注入 */
  const confirmManual = async (point: ManualPoint) => {
    const autoStart = pendingStart.current;
    pendingStart.current = false;
    setShowMap(false);
    setManual(point);
    setItem(MANUAL_KEY, JSON.stringify(point));
    if (!mocking && !autoStart) return;
    try {
      await startManualLocationSync(point.lat, point.lng);
      setMocking(true);
      setMockPoint({ lat: point.lat, lng: point.lng });
    } catch (e) {
      setError(String(e));
    }
  };

  // ---------- 网络直发 ----------
  /**
   * 把坐标直接写进签到报文发给服务端。
   *
   * 与「位置同步」完全独立：开关不用开，开着也不影响——直发不读也不改系统定位，
   * 报文里没有 `isMock` 这类来源标记。坐标口径与注入保持一致：
   * 教师坐标是 WGS84 原样传，地图选点是 GCJ02 由 Rust 侧转换。
   */
  const sendDirect = async (waitSecs?: number) => {
    if (location === null || directing) return;
    if (manual === null && !teacherPointValid) {
      setError("这次活动没有教师坐标，先选一个点再直发");
      return;
    }
    setError(null);
    setDirect(null);
    const point =
      manual !== null
        ? { lat: manual.lat, lng: manual.lng, address: manual.address, gcj: true }
        : {
            lat: location.lat,
            lng: location.lng,
            address: location.address || location.label,
            gcj: false,
          };
    setDirecting(true);
    try {
      setDirect(
        await signLocationDirect(
          uid,
          location.active_id,
          location.course_id,
          location.class_id,
          point.lat,
          point.lng,
          point.address || "签到点",
          point.gcj,
          waitSecs,
        ),
      );
    } catch (e) {
      setError(String(e));
    } finally {
      setDirecting(false);
    }
  };

  /** 清除手动选点：回落教师位置（注入中则切换，无教师位置则停止注入） */
  const clearManual = async () => {
    setManual(null);
    removeItem(MANUAL_KEY);
    if (!mocking) return;
    try {
      if (location !== null && teacherPointValid) {
        await startLocationSync(location.active_id);
        setMockPoint(gcj);
      } else {
        await stopSync();
      }
    } catch (e) {
      setError(String(e));
    }
  };

  // ---------- 手势编码解析 ----------
  const gesture = (() => {
    if (location !== null) return null;
    try {
      return { points: parseGestureCode((activity as GestureActivity).sign_code), error: null };
    } catch (e) {
      return { points: [] as number[], error: (e as Error).message };
    }
  })();

  return (
    <div className="page">
      <header className="page-head">
        <button className="icon-btn" onClick={onBack} aria-label="返回签到活动">
          ‹
        </button>
        <div className="detail-title">
          <h1 className="logo logo-sm">{location !== null ? "位置签到" : "手势签到"}</h1>
          <p className="tagline">
            {courseName} · 进行中
          </p>
        </div>
      </header>

      {error !== null && (
        <div className="banner banner-error">
          <span>{error}</span>
          <button className="link" onClick={() => setError(null)}>
            知道了
          </button>
        </div>
      )}

      {location !== null ? (
        <>
          {!teacherPointValid ? (
            <div className="empty">
              <p>{location.label || "未取到教师位置"}</p>
              <p className="ops-sub">请用下方「手动选点」补一个位置后再同步或直发。</p>
            </div>
          ) : gcj === null ? (
            <div className="empty">
              <div className="spinner" />
              <p>正在换算坐标…</p>
            </div>
          ) : (
            <div className="sign-map" ref={mapBoxRef} />
          )}

          <div className="ops">
            <div className="ops-head">
              <span className="ops-title">教师位置</span>
              <span className="ops-chip">
                {teacherPointValid ? `±${Math.round(location.accuracy)} 米` : "位置未知"}
              </span>
            </div>
            <div className="ops-row">
              <div className="ops-main">
                <div className="ops-name">{location.address || location.label || "已定位"}</div>
                <div className="ops-sub">
                  {teacherPointValid
                    ? `${location.accuracy <= 50 ? "楼栋级误差" : "地址推算，误差较大"} · ${location.lat.toFixed(5)}, ${location.lng.toFixed(5)}`
                    : "未取到教师坐标，需要手动选点"}
                </div>
              </div>
            </div>
          </div>

          <div className="ops">
            <div className="ops-head">
              <span className="ops-title">位置修改 · 操作台</span>
              <span className="ops-chip">
                {manual !== null ? "手动位置生效中" : "使用教师位置"}
              </span>
            </div>

            <div className="ops-row">
              <div className="ops-main">
                <div className="ops-name">手动选点</div>
                <div className="ops-sub">
                  {manual !== null
                    ? `${manual.address || "已选位置"}（${manual.lat.toFixed(5)}, ${manual.lng.toFixed(5)}）`
                    : "选点后优先生效"}
                </div>
              </div>
              <div className="ops-actions">
                <button className="mini jade" onClick={() => setShowMap(true)}>
                  {manual !== null ? "重选" : "选点"}
                </button>
                {manual !== null && (
                  <button className="mini" onClick={() => void clearManual()}>
                    清除
                  </button>
                )}
              </div>
            </div>

            <div className="ops-row">
              <div className="ops-main">
                <div className="ops-name">模拟定位</div>
                <div className="ops-sub">
                  {mocking && mockPoint !== null
                    ? `${sourceName}同步中 → ${mockPoint.lat.toFixed(5)}, ${mockPoint.lng.toFixed(5)}`
                    : manual !== null
                      ? android
                        ? "开启后所有 APP 的定位都会变成手动位置"
                        : "开启后青签内置浏览器里的网页会使用手动位置"
                      : android
                        ? "开启后所有 APP 的定位都会变成教师位置"
                        : "开启后青签内置浏览器里的网页会使用教师位置"}
                </div>
              </div>
              <button
                className={`switch${mocking ? " on" : ""}`}
                onClick={() => void toggle()}
                aria-label="位置同步开关"
              >
                <span className="knob" />
              </button>
            </div>
          </div>

          <button className="btn-block" onClick={() => void toggle()}>
            {mocking ? "关闭位置同步" : "开启位置同步"}
          </button>

          <p className="ops-tip">
            {mocking
              ? android
                ? "坐标已写入系统定位，现在去学习通打开这条签到完成即可；结束后回来关闭开关。"
                : "模拟坐标已生效：在青签内置浏览器里打开需要定位的网页即可；结束后回来关闭开关。"
              : android
                ? "位置同步要配合学习通 App 使用：注入定位后由学习通自己提交，报文里会带模拟定位标记。"
                : "PC 端模拟定位只作用于青签内置浏览器，不会改变学习通客户端的定位。"}
          </p>

          {/* 网络直发：与上面的位置同步互不影响，开关状态无关 */}
          <div className="ops">
            <div className="ops-head">
              <span className="ops-title">网络直发 · 不经过系统定位</span>
              <span className="ops-chip">
                {manual !== null ? "发送手动位置" : "发送教师位置"}
              </span>
            </div>

            <div className="ops-row">
              <div className="ops-main">
                <div className="ops-name">直接提交签到</div>
                <div className="ops-sub">
                  {manual !== null
                    ? `${manual.address || "已选位置"}（${manual.lat.toFixed(5)}, ${manual.lng.toFixed(5)}）`
                    : `${location.address || location.label || "教师位置"}（${location.lat.toFixed(5)}, ${location.lng.toFixed(5)}）`}
                </div>
                <div className="ops-sub ops-target">
                  本次直发 → {courseName} · 位置签到
                </div>
              </div>
              <div className="ops-actions">
                <button
                  className="mini jade"
                  onClick={() => void sendDirect()}
                  disabled={directing}
                >
                  {directing ? "发送中…" : "直发"}
                </button>
                <button
                  className="mini"
                  onClick={() => void sendDirect(90)}
                  disabled={directing}
                  title="教师开了人机验证/人脸时用：先去学习通做验证，青签每秒敲一次，谁先到算谁"
                >
                  {directing ? "守候中…" : "等验证后发"}
                </button>
              </div>
            </div>

            {direct !== null && (
              <div className="ops-row">
                <div className="ops-main">
                  <div className="ops-name">{direct.ok ? "服务端已接受" : "未通过"}</div>
                  <div className="ops-sub">{direct.message}</div>
                  {direct.attempts.length > 1 && (
                    <div className="ops-sub">尝试：{direct.attempts.join("；")}</div>
                  )}
                </div>
              </div>
            )}

            <p className="ops-tip">
              直发只把「姓名 + 坐标 + 地址」写进签到报文，不读也不改系统定位；滑块验证、
              人脸识别这类环节仍需在学习通里自己完成。
            </p>
          </div>
        </>
      ) : (
        gesture !== null && (
          <div className="ops">
            <div className="ops-head">
              <span className="ops-title">手势签到 · 操作台</span>
              <span className="ops-code">{(activity as GestureActivity).sign_code}</span>
            </div>

            <p className="ops-tip ops-tip-top">
              点位编号从左到右、从上到下为 1-9，按上面的顺序依次连线。
            </p>

            {gesture.error !== null ? (
              <p className="gesture-error">{gesture.error}</p>
            ) : (
              <>
                <GesturePad points={gesture.points} />
                <p className="gesture-seq">{gesture.points.join(" → ")}</p>
                <p className="ops-tip">
                  打开学习通里对应的签到页，按上面的顺序把九宫格画一遍即可。
                </p>
              </>
            )}
          </div>
        )
      )}

      {/* 地图选点覆盖层：初始视野优先已选手选位置，其次教师位置（都传 GCJ02） */}
      {showMap && (
        <MapPicker
          initial={
            manual ??
            (gcj !== null ? { lat: gcj.lat, lng: gcj.lng } : { lat: 43.88, lng: 125.32 })
          }
          teacher={location !== null ? { lat: location.lat, lng: location.lng } : null}
          onConfirm={confirmManual}
          onClose={() => {
            // 取消选点：本次「为开同步而选点」作废，开关保持关闭
            pendingStart.current = false;
            setShowMap(false);
          }}
        />
      )}
    </div>
  );
}
