import { useEffect, useRef, useState } from "react";
import L from "leaflet";
import "leaflet/dist/leaflet.css";
import type { ManualPoint } from "../types";
import { locateSelf, reverseGeocode, toGCJ02 } from "../api";
import { addBaseTiles } from "../mapTiles";

interface Props {
  /** 地图初始视野中心（GCJ02） */
  initial: { lat: number; lng: number };
  /** 教师位置（WGS84，无进行中活动时为 null），显示红色「师」图钉 */
  teacher: { lat: number; lng: number } | null;
  onConfirm: (point: ManualPoint) => void;
  onClose: () => void;
}

/** 自身位置图钉：蓝底白边圆点（地图 APP 定位点风格） */
const SELF_ICON = L.divIcon({
  className: "map-pin",
  html: '<div class="self-dot"></div>',
  iconSize: [22, 22],
  iconAnchor: [11, 11],
});

/** 教师位置图钉：红色水滴 + 「师」字 */
const TEACHER_ICON = L.divIcon({
  className: "map-pin",
  html: '<div class="teacher-pin"><span>师</span></div>',
  iconSize: [30, 30],
  iconAnchor: [15, 30],
});

/**
 * 全屏地图选点（腾讯矢量瓦片，GCJ02 坐标系）。
 * 「自身位置」蓝点 = 待确认的选点：默认由右下角「我」按钮取真实 GPS，
 * 点击地图任意位置会更新自身位置为点击处；「师」按钮飞到教师位置。
 * 确认时返回自身位置（可被手动修正过）。
 */
export default function MapPicker({ initial, teacher, onConfirm, onClose }: Props) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const mapRef = useRef<L.Map | null>(null);
  const selfMarkerRef = useRef<L.Marker | null>(null);
  const teacherMarkerRef = useRef<L.Marker | null>(null);
  /** 自身位置（GCJ02），即待确认的选点 */
  const [self, setSelf] = useState<{ lat: number; lng: number } | null>(null);
  const [teacherGcj, setTeacherGcj] = useState<{ lat: number; lng: number } | null>(null);
  const [address, setAddress] = useState<string | null>(null);
  const [resolving, setResolving] = useState(false);
  const [locating, setLocating] = useState(false);
  const [error, setError] = useState<string | null>(null);

  /** 放置/移动 marker 的统一入口 */
  const placeMarker = (which: "self" | "teacher", lat: number, lng: number) => {
    const map = mapRef.current;
    if (map === null) return;
    const icon = which === "self" ? SELF_ICON : TEACHER_ICON;
    const ref = which === "self" ? selfMarkerRef : teacherMarkerRef;
    if (ref.current === null) {
      ref.current = L.marker([lat, lng], { icon }).addTo(map);
    } else {
      ref.current.setLatLng([lat, lng]);
    }
  };

  useEffect(() => {
    if (containerRef.current === null) return;
    const map = L.map(containerRef.current, {
      center: [initial.lat, initial.lng],
      zoom: 16,
    });
    mapRef.current = map;
    addBaseTiles(map);

    // 点击地图 = 更新自身位置为点击处
    map.on("click", (e: L.LeafletMouseEvent) => {
      const { lat, lng } = e.latlng;
      setSelf({ lat, lng });
      placeMarker("self", lat, lng);
    });
    return () => {
      map.remove();
      mapRef.current = null;
      selfMarkerRef.current = null;
      teacherMarkerRef.current = null;
    };
    // 初始视野只在挂载时生效，地图实例不随 initial 重建
  }, []);

  // 教师位置（WGS84）→ GCJ02 → 显示图钉
  useEffect(() => {
    if (teacher === null) return;
    let cancelled = false;
    toGCJ02(teacher.lat, teacher.lng)
      .then((p) => {
        if (cancelled) return;
        setTeacherGcj(p);
        placeMarker("teacher", p.lat, p.lng);
      })
      .catch((e) => setError(String(e)));
    return () => {
      cancelled = true;
    };
    // eslint 未配置；teacher 变化时重新定位图钉
  }, [teacher]);

  // 自身位置变化 → 逆地理解析地址（地址纯显示；解析失败报错但不阻塞确认）
  useEffect(() => {
    if (self === null) return;
    let cancelled = false;
    setResolving(true);
    setAddress(null);
    setError(null);
    reverseGeocode(self.lat, self.lng)
      .then((a) => {
        if (!cancelled) setAddress(a);
      })
      .catch((e) => {
        if (!cancelled) setError(String(e));
      })
      .finally(() => {
        if (!cancelled) setResolving(false);
      });
    return () => {
      cancelled = true;
    };
  }, [self]);

  /** 「师」按钮：飞到教师位置 */
  const flyTeacher = () => {
    if (teacherGcj === null) return;
    mapRef.current?.flyTo([teacherGcj.lat, teacherGcj.lng], 17, { duration: 0.5 });
  };

  /** 「我」按钮：取一次真实 GPS 定位并飞过去 */
  const locate = async () => {
    setLocating(true);
    setError(null);
    try {
      const p = await locateSelf();
      setSelf(p);
      placeMarker("self", p.lat, p.lng);
      mapRef.current?.flyTo([p.lat, p.lng], 17, { duration: 0.5 });
    } catch (e) {
      setError(String(e));
    } finally {
      setLocating(false);
    }
  };

  return (
    <div className="map-overlay">
      <header className="page-head">
        <button className="icon-btn" onClick={onClose} aria-label="返回">
          ‹
        </button>
        <div className="detail-title">
          <h1 className="logo logo-sm">选择位置</h1>
          <p className="tagline">点击地图修正自身位置，或用右下角按钮定位</p>
        </div>
      </header>

      {error !== null && (
        <div className="banner banner-error map-banner">
          {error}
          <button className="link" onClick={() => setError(null)}>
            知道了
          </button>
        </div>
      )}

      <div className="map-area">
        <div ref={containerRef} className="map-canvas" />
        <div className="map-fabs">
          <button
            className="map-fab"
            onClick={flyTeacher}
            disabled={teacherGcj === null}
            aria-label="定位到教师位置"
            title="教师位置"
          >
            师
          </button>
          <button
            className="map-fab"
            onClick={locate}
            disabled={locating}
            aria-label="定位到自身位置"
            title="自身位置"
          >
            {locating ? "…" : "我"}
          </button>
        </div>
      </div>

      <div className="map-confirm-bar">
        {self === null ? (
          <p className="map-tip">点「我」获取真实定位，或直接点击地图选点</p>
        ) : (
          <>
            <div className="map-picked">
              <div className="map-addr">
                {resolving ? "正在解析地址…" : address ?? "（地址未解析）"}
              </div>
              <div className="map-coord">
                {self.lat.toFixed(5)}, {self.lng.toFixed(5)}
              </div>
            </div>
            <button
              className="map-confirm-btn"
              onClick={() =>
                onConfirm({ lat: self.lat, lng: self.lng, address: address ?? "" })
              }
            >
              确认
            </button>
          </>
        )}
      </div>
    </div>
  );
}
