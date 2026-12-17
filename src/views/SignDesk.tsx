import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { CSSProperties } from "react";
import { listen } from "@tauri-apps/api/event";
import { getItem, removeItem, setItem } from "../qqstore";
import type {
  AccountInfo,
  AccountIssue,
  Course,
  DirectSignOutcome,
  GestureActivity,
  LocationActivity,
  ManualPoint,
  Platform,
  SignCodeActivity,
  SignCourseContext,
  SignNotice,
} from "../types";
import {
  getCourses,
  getRenCaiYaSignCode,
  isAndroidClient,
  listAccountIssues,
  listSignNotices,
  mockLocationStatus,
  scanCourse,
  scanSignActivities,
  signLocationDirect,
  startLocationSync,
  startManualLocationSync,
  stopLocationSync,
  toGCJ02,
} from "../api";
import { confirmDialog } from "../dialog";
import GesturePad, { parseGestureCode } from "../components/GesturePad";
import { pushBackHandler } from "../backNav";
import MapPicker from "./MapPicker";

interface Props {
  platform: Platform;
  /** 当前平台已登录的账号（父组件账号页上抛） */
  accounts: AccountInfo[];
  /** 从哪张账号卡片进来的：默认选中这个账号，避免多账号信息混在一起 */
  initialUid: string | null;
  /** 点击系统通知带进来的签到 key */
  focusKey: string | null;
  /** 消费掉 pending 通知后回调，父组件清空 focusKey，避免下次进页面又跳回去 */
  onFocusConsumed: () => void;
  /**
   * 课程页带进来的「本课程 + 已扫好的签到数据」。
   *
   * 有值时扫描范围锁在这门课，`scan` 直接铺开、不再重扫；
   * 无值（底部栏进入）时默认全局范围。
   */
  course: SignCourseContext | null;
  /** 上下文已经消费，父组件清空，避免下次进签到台又锁回这门课 */
  onCourseConsumed: () => void;
}

/** localStorage 持久化键：手动选点（重启保留） */
const MANUAL_KEY = "manualPoint";

/**
 * 失败明细最多展开多少条。
 *
 * 课程多时可能一次返回几十条同类失败（已截止、解析失败），
 * 全量铺开会把整页撑成一个错误日志，反而盖住签到列表本身。
 */
const MAX_FAILURE_LINES = 5;

const PLATFORM_LABEL: Record<Platform, string> = {
  chaoxing: "学习通",
  rencaiya: "人才呀博思",
};

/**
 * 位置活动 + 展示用的 GCJ02 坐标。
 * 后端下发的是 WGS84（要原样注入系统定位 provider），界面和地图瓦片要求 GCJ02，
 * 扫描完成时统一换算一次缓存，避免同一字段两种口径混用。
 */
interface LocatedActivity extends LocationActivity {
  gcjLat: number;
  gcjLng: number;
}

/**
 * 签到台里的一条活动。
 *
 * 学习通的位置/手势活动只来自手动扫描（进入课程页时也会扫一次本节课），
 * 博思签到来自后台监控（博思没有推送通道）。两者用
 * `key`（platform:uid:activity_id）对齐：扫描结果优先，通知只补没扫到的部分。
 */
type SignItem =
  | {
      kind: "location";
      key: string;
      uid: string;
      courseName: string;
      title: string;
      startMs: number;
      act: LocatedActivity;
    }
  | {
      kind: "gesture";
      key: string;
      uid: string;
      courseName: string;
      title: string;
      startMs: number;
      act: GestureActivity;
    }
  | {
      kind: "signcode";
      key: string;
      uid: string;
      courseName: string;
      title: string;
      startMs: number;
      act: SignCodeActivity;
    }
  | {
      kind: "code";
      key: string;
      uid: string;
      courseName: string;
      title: string;
      startMs: number;
      notice: SignNotice;
    }
  | {
      kind: "other";
      key: string;
      uid: string;
      courseName: string;
      title: string;
      startMs: number;
      notice: SignNotice;
    };

/** 扫描进度：位置扫描占前 50%，手势扫描占后 50%，两条进度合成一条 */
interface CombinedProgress {
  label: string;
  pct: number;
}

/**
 * 扫描范围：全局遍历所有未结课课程，或只扫用户选中的这一门。
 *
 * 单课程走 `scan_course`（与课程页同一个命令、同一份 30 秒缓存），
 * 请求量从「课程数」降到 1；全局仍走 `scan_sign_activities`。
 */
type ScanScope = { kind: "all" } | { kind: "course"; course: Course };

interface CodeState {
  value: string | null;
  error: string | null;
}

/**
 * 签到台：原「功能」（代签）与「通知」合并后的单页。
 *
 * 上半是进行中的签到活动，点哪条，下半的操作台就切换成对应方式：
 * 位置签到 → 手动选点 + 位置同步；手势签到 → 编码 + 九宫格；
 * 博思 → 四位签到码；扫描覆盖不到的签到类型只做提示，不假装能处理。
 */
export default function SignDesk({
  platform,
  accounts,
  initialUid,
  focusKey,
  onFocusConsumed,
  course,
  onCourseConsumed,
}: Props) {
  const usable = accounts.filter((a) => !a.error);

  // 用户手动选的账号；accounts 是父组件异步上抛的，生效账号必须由 props 派生
  const [pickedUid, setPickedUid] = useState<string | null>(initialUid);

  // 从别的账号卡片再次进入时（组件不会卸载），把默认账号跟过去
  useEffect(() => {
    if (initialUid !== null) setPickedUid(initialUid);
  }, [initialUid]);

  const uid =
    pickedUid !== null && usable.some((a) => a.uid === pickedUid)
      ? pickedUid
      : (usable[0]?.uid ?? null);

  const [scanning, setScanning] = useState(false);
  const [progress, setProgress] = useState<CombinedProgress | null>(null);
  const [located, setLocated] = useState<LocatedActivity[] | null>(null);
  const [gestures, setGestures] = useState<GestureActivity[] | null>(null);
  const [signCodes, setSignCodes] = useState<SignCodeActivity[] | null>(null);
  const [notices, setNotices] = useState<SignNotice[] | null>(null);
  const [issues, setIssues] = useState<AccountIssue[]>([]);
  const [failures, setFailures] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [lastCheck, setLastCheck] = useState<number | null>(null);

  // ---------- 扫描范围 ----------
  const [scope, setScope] = useState<ScanScope>({ kind: "all" });
  const [scopeOpen, setScopeOpen] = useState(false);
  /** 课程列表懒加载：第一次展开下拉才请求，之后复用 */
  const [courses, setCourses] = useState<Course[] | null>(null);
  const [coursesLoading, setCoursesLoading] = useState(false);
  const [coursesError, setCoursesError] = useState<string | null>(null);

  // 博思签到码：按 key 缓存，重复选中不重复请求
  const [codes, setCodes] = useState<Record<string, CodeState>>({});
  const codeRequests = useRef(new Set<string>());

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
  // ---------- 网络直发状态 ----------
  const [directing, setDirecting] = useState(false);
  const [direct, setDirect] = useState<DirectSignOutcome | null>(null);
  /**
   * 本次选点是不是「为了开同步」。
   *
   * 没有教师位置时，点开关会直接打开选点页；用户确认后要立刻开始注入，
   * 而不是只把点存下来再让他点第二次开关。
   */
  const pendingStart = useRef(false);

  // 地图选点是覆盖层：返回键先关它，而不是退出签到页
  useEffect(() => {
    if (!showMap) return;
    return pushBackHandler(() => setShowMap(false));
  }, [showMap]);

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

  /**
   * 把一次扫描结果铺进列表。
   *
   * 位置活动原样保留 WGS84（注入要用），额外缓存 GCJ02 给界面和地图；
   * 全局扫描与单课程扫描共用这一份收口，避免两边字段口径不一致。
   */
  const applyScan = useCallback(
    async (result: {
      locations: LocationActivity[];
      gestures: GestureActivity[];
      codes: SignCodeActivity[];
      failures: string[];
    }) => {
      const items = await Promise.all(
        result.locations.map(async (it) => {
          const g = await toGCJ02(it.lat, it.lng);
          return { ...it, gcjLat: g.lat, gcjLng: g.lng };
        }),
      );
      setLocated(items);
      setGestures(result.gestures);
      setSignCodes(result.codes);
      setFailures(result.failures);
    },
    [],
  );

  // ---------- 扫描：全局遍历 / 只扫选中的一门课 ----------
  const scan = useCallback(
    async (u: string, s: ScanScope, force = false) => {
      setScanning(true);
      setError(null);
      setFailures([]);
      // 位置与手势来自同一批接口，一次遍历出两个桶；请求量只有原来的 1/2
      setProgress({ label: "正在扫描签到", pct: 0 });

      try {
        if (s.kind === "all") {
          const outcome = await scanSignActivities(u, (p) =>
            setProgress({
              label: "正在扫描签到",
              pct: p.total > 0 ? Math.round((p.current / p.total) * 100) : 0,
            }),
          );
          await applyScan(outcome);
        } else {
          // 单课程：只打这一门课的接口，其余课程一个请求都不发
          setProgress({ label: `正在扫描 ${s.course.name}`, pct: 40 });
          const outcome = await scanCourse(u, s.course, force);
          await applyScan(outcome);
          setProgress({ label: `已扫描 ${s.course.name}`, pct: 100 });
        }
      } catch (e) {
        // 整次失败（含限流）保留上一次结果，只提示错误，
        // 不能清空让人误以为「没有签到」
        setError(`签到扫描失败：${String(e)}`);
      }

      setProgress(null);
      setScanning(false);
      setLastCheck(Date.now());
    },
    [applyScan],
  );

  // ---------- 后台监控通知 ----------
  const refreshNotices = useCallback(async () => {
    try {
      const [list, accountIssues] = await Promise.all([
        listSignNotices(),
        listAccountIssues(),
      ]);
      // 签到台跟着当前平台走：在学习通账号页就只列学习通的签到
      setNotices(list.filter((n) => n.platform === platform));
      setIssues(accountIssues.filter((i) => i.platform === platform));
      setLastCheck(Date.now());
    } catch (e) {
      setError(String(e));
    }
  }, [platform]);

  useEffect(() => {
    void refreshNotices();
    // 监控每轮发现新签到都会广播，收到就重拉列表（不重扫课程）
    const unlisten = listen<SignNotice>("sign-notice", () => {
      void refreshNotices();
    });
    return () => {
      void unlisten.then((f) => f());
    };
  }, [refreshNotices]);

  /**
   * 课程页带着扫描结果进来：锁定范围到这门课并直接铺开，不再打一遍接口。
   *
   * `hydrated` 记最后一次消费过的上下文对象，避免 onCourseConsumed 把 prop
   * 置空后又被当成「新上下文」处理。
   */
  const hydrated = useRef<SignCourseContext | null>(null);
  useEffect(() => {
    if (course === null || hydrated.current === course) return;
    hydrated.current = course;
    setScope({ kind: "course", course: course.course });
    setSelectedKey(null);
    void applyScan(course.scan).catch((e) => setError(String(e)));
    setLastCheck(Date.now());
    onCourseConsumed();
  }, [course, applyScan, onCourseConsumed]);

  /** 换账号后旧范围（属于上一个账号的课程）必须作废，否则会拿错账号的课去扫 */
  const scopeUid = useRef<string | null>(null);
  useEffect(() => {
    if (uid === null) return;
    if (scopeUid.current !== null && scopeUid.current !== uid) {
      setScope({ kind: "all" });
      setCourses(null);
      setLocated(null);
      setGestures(null);
      setSignCodes(null);
      setFailures([]);
      setLastCheck(null);
      setSelectedKey(null);
    }
    scopeUid.current = uid;
  }, [uid]);

  /** 展开扫描范围下拉：课程列表只在第一次展开时请求 */
  const toggleScope = () => {
    const next = !scopeOpen;
    setScopeOpen(next);
    if (!next || courses !== null || coursesLoading || uid === null) return;
    setCoursesLoading(true);
    setCoursesError(null);
    getCourses(uid)
      .then((list) => setCourses(list))
      .catch((e) => setCoursesError(String(e)))
      .finally(() => setCoursesLoading(false));
  };

  /** 选定范围：立刻按新范围扫一次；全局/单课都走各自的命令 */
  const pickScope = (s: ScanScope) => {
    setScope(s);
    setScopeOpen(false);
    setSelectedKey(null);
    // 不强制刷新：单课扫描在 Rust 侧有 30 秒缓存，刚在课程页扫过就零请求复用；
    // 需要拿最新状态时点「重新扫描」，那条路径才是 force
    if (uid !== null) void scan(uid, s, false);
  };

  // ---------- 统一活动列表 ----------
  const items = useMemo<SignItem[]>(() => {
    const out: SignItem[] = [];
    const seen = new Set<string>();

    if (platform === "chaoxing") {
      for (const act of located ?? []) {
        const key = `chaoxing:${uid}:${act.active_id}`;
        seen.add(key);
        out.push({
          kind: "location",
          key,
          uid: uid ?? "",
          courseName: act.course_name,
          title: act.name_two || "位置签到",
          startMs: act.start_time,
          act,
        });
      }
      for (const act of gestures ?? []) {
        const key = `chaoxing:${uid}:${act.active_id}`;
        seen.add(key);
        out.push({
          kind: "gesture",
          key,
          uid: uid ?? "",
          courseName: act.course_name,
          title: act.name_two || "手势签到",
          startMs: act.start_time,
          act,
        });
      }
      for (const act of signCodes ?? []) {
        const key = `chaoxing:${uid}:${act.active_id}`;
        seen.add(key);
        out.push({
          kind: "signcode",
          key,
          uid: uid ?? "",
          courseName: act.course_name,
          title: act.name_two || "验证码签到",
          startMs: act.start_time,
          act,
        });
      }
    }

    // 通知补口：目前只有博思后台监控会产出通知；学习通已停止轮询扫描
    for (const n of notices ?? []) {
      // 学习通只列当前账号：位置 / 手势扫描只覆盖选中的账号，
      // 别的账号的签到混进来会落到「其它签到」，反而误导
      if (platform === "chaoxing" && n.uid !== uid) continue;
      // 扫描进行中先不把学习通通知当作「其它签到」：活动类型还没扫出来，
      // 一条位置签到会被误判成不支持的类型；扫描结束再按 key 归一
      if (platform === "chaoxing" && scanning) continue;
      // 限定在某门课时，别的课程的通知也不该混进来——范围就是用户选的那门课
      if (platform === "chaoxing" && scope.kind === "course" && n.course_name !== scope.course.name)
        continue;
      if (seen.has(n.key)) continue;
      seen.add(n.key);
      out.push({
        kind: n.platform === "rencaiya" ? "code" : "other",
        key: n.key,
        uid: n.uid,
        courseName: n.course_name,
        title: n.title,
        startMs: n.sort_ms,
        notice: n,
      });
    }

    // 新发起的排前面；无时间戳（博思）落在最后
    out.sort((a, b) => b.startMs - a.startMs);
    return out;
  }, [platform, uid, located, gestures, signCodes, notices, scanning, scope]);

  // 选中项失效（活动结束 / 切换账号）时回落到第一条
  useEffect(() => {
    if (items.length === 0) {
      if (selectedKey !== null) setSelectedKey(null);
      return;
    }
    if (selectedKey === null || !items.some((i) => i.key === selectedKey)) {
      setSelectedKey(items[0].key);
    }
  }, [items, selectedKey]);

  // 系统通知带着账号来：key 是 platform:uid:activity_id，
  // 先把账号切过去，否则跨账号的签到在当前列表里根本不存在
  useEffect(() => {
    if (focusKey === null) return;
    const parts = focusKey.split(":");
    if (parts[0] !== platform) return;
    const target = parts[1];
    if (accounts.some((a) => a.uid === target)) setPickedUid(target);
  }, [focusKey, platform, accounts]);

  // 系统通知点进来：找到对应活动并选中（同一个 key 只处理一次）
  const focused = useRef<string | null>(null);
  useEffect(() => {
    if (focusKey === null || focused.current === focusKey) return;
    if (!items.some((i) => i.key === focusKey)) return;
    focused.current = focusKey;
    setSelectedKey(focusKey);
    onFocusConsumed();
  }, [items, focusKey, onFocusConsumed]);

  const selected = items.find((i) => i.key === selectedKey) ?? null;
  const location = selected !== null && selected.kind === "location" ? selected : null;
  /**
   * 教师「真给了坐标」的位置活动。
   *
   * 有的活动老师只在地图上圈点、或签到页改版没下发地址，后端会以 0,0 占位
   * 把活动照常列出来。0,0 是几内亚湾，绝不能拿去注入定位——这里统一当「没有
   * 教师位置」处理，逼用户手动选点。
   */
  const teacherAct =
    location !== null && (location.act.lat !== 0 || location.act.lng !== 0) ? location.act : null;
  // 网络直发的目标：优先当前选中的位置活动，没选就用扫到的第一条
  const directTarget = location ?? items.find((i) => i.kind === "location") ?? null;
  // 位置同步写的是系统定位，跟哪节课、有没有签到活动无关：
  // 学习通页常驻操作台，不再等扫描到位置活动才出现。
  const locationOpsVisible = platform === "chaoxing";

  // ---------- 博思签到码：选中即取 ----------
  const codeKey = selected !== null && selected.kind === "code" ? selected.notice.key : null;
  useEffect(() => {
    if (selected === null || selected.kind !== "code") return;
    const key = selected.notice.key;
    if (codes[key] !== undefined || codeRequests.current.has(key)) return;
    codeRequests.current.add(key);
    setCodes((prev) => ({ ...prev, [key]: { value: null, error: null } }));
    getRenCaiYaSignCode(
      selected.notice.uid,
      selected.notice.course_id,
      Number(selected.notice.activity_id),
    )
      .then((value) => {
        setCodes((prev) => ({ ...prev, [key]: { value, error: null } }));
      })
      .catch((e) => {
        setCodes((prev) => ({ ...prev, [key]: { value: null, error: String(e) } }));
      })
      .finally(() => {
        codeRequests.current.delete(key);
      });
  }, [selected, codes]);

  // ---------- 位置同步操作 ----------
  const sourceName = manual !== null ? "手动位置" : "教师位置";
  // Android 写系统定位；桌面端只覆盖青签内置浏览器，文案必须如实区分
  const android = isAndroidClient();

  const pick = async (item: SignItem) => {
    setSelectedKey(item.key);
    // 同步进行中且无手动选点时切换目标 → 直接切换注入坐标
    if (item.kind === "location" && mocking && manual === null) {
      if (item.act.lat === 0 && item.act.lng === 0) return;
      try {
        await startLocationSync(item.act.active_id);
        setMockPoint({ lat: item.act.gcjLat, lng: item.act.gcjLng });
      } catch (e) {
        setError(String(e));
      }
    }
  };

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
      } else if (teacherAct !== null) {
        await startLocationSync(teacherAct.active_id);
        setMocking(true);
        setMockPoint({ lat: teacherAct.gcjLat, lng: teacherAct.gcjLng });
      } else {
        // 没有教师位置、也没手动选点：直接进选点页，确认后立刻开启同步。
        // 位置同步写的是系统定位，本来就不依赖「这门课扫到了位置活动」。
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

  /** 清除手动选点：回落教师位置（注入中则切换，无教师位置则停止注入） */
  const clearManual = async () => {
    setManual(null);
    removeItem(MANUAL_KEY);
    if (!mocking) return;
    try {
      if (teacherAct !== null) {
        await startLocationSync(teacherAct.active_id);
        setMockPoint({ lat: teacherAct.gcjLat, lng: teacherAct.gcjLng });
      } else {
        await stopSync();
      }
    } catch (e) {
      setError(String(e));
    }
  };

  /**
   * 网络直发：把坐标直接写进签到报文，完全不碰系统定位。
   *
   * 和上面的位置同步互不影响——同步开着也不会改变这条要走的数据，
   * 同步关着也能用。滑块、人脸仍要在学习通里完成。
   */
  const sendDirect = async () => {
    if (uid === null) {
      setError("还没有可用账号");
      return;
    }
    if (directTarget === null || directTarget.kind !== "location") {
      setError("先扫描出位置签到活动，再用网络直发");
      return;
    }
    const point =
      manual !== null
        ? { lat: manual.lat, lng: manual.lng, address: manual.address, gcj: true }
        : {
            lat: directTarget.act.lat,
            lng: directTarget.act.lng,
            address: directTarget.act.address,
            gcj: false,
          };
    if (point.lat === 0 && point.lng === 0) {
      setError("这次活动没有教师坐标，先选一个点再直发");
      return;
    }
    setError(null);
    setDirecting(true);
    try {
      setDirect(
        await signLocationDirect(
          uid,
          directTarget.act.active_id,
          directTarget.act.course_id,
          directTarget.act.class_id,
          point.lat,
          point.lng,
          point.address,
          point.gcj,
        ),
      );
    } catch (e) {
      setError(String(e));
    } finally {
      setDirecting(false);
    }
  };

  // ---------- 手势编码解析 ----------
  const gesture = useMemo(() => {
    if (selected === null || selected.kind !== "gesture") return null;
    try {
      return { points: parseGestureCode(selected.act.sign_code), error: null };
    } catch (e) {
      return { points: [] as number[], error: (e as Error).message };
    }
  }, [selected]);

  const refreshAll = () => {
    void refreshNotices();
    if (platform === "chaoxing" && uid !== null) void scan(uid, scope, true);
  };

  /**
   * 重新扫描前的确认。
   *
   * 这条按钮嵌在整栏的点击区里，靠近右侧边缘，很容易在切换范围时误触；
   * 连点还会短时间内重复打学习通接口，撞上限流。所以显式确认一次，
   * 并把当前范围写进提示，避免扫错课程。
   */
  const requestRescan = async () => {
    const range = scope.kind === "course" ? scope.course.name : "全部课程";
    const ok = await confirmDialog({
      title: "重新扫描",
      message: `重新扫描「${range}」？\n过于频繁可能触发学习通频率限制。`,
      confirmText: "扫描",
    });
    if (!ok) return;
    refreshAll();
  };

  /** 状态栏中间的时间/进度文案：扫描中显示进度，否则显示上次扫描时刻 */
  const scanTimeText = scanning
    ? progress?.label ?? "正在扫描…"
    : lastCheck === null
      ? "尚未扫描"
      : `上次 ${new Date(lastCheck).toLocaleTimeString("zh-CN", {
          hour: "2-digit",
          minute: "2-digit",
        })}`;

  const showEmpty =
    !scanning &&
    items.length === 0 &&
    failures.length === 0 &&
    (platform === "chaoxing" ? located !== null || gestures !== null : notices !== null);

  return (
    <div className="page">
      {/* 下拉的点击遮罩：点空白处收起，避免范围面板一直挡住列表 */}
      {scopeOpen && (
        <button
          className="scan-scope-backdrop"
          onClick={() => setScopeOpen(false)}
          aria-label="收起扫描范围"
        />
      )}
      <header className="page-head sign-head">
        <div className="detail-title">
          <h1 className="logo logo-sm">签到</h1>
          <p className="tagline">进行中的签到都在这里处理</p>
        </div>
      </header>

      {/* 状态栏本身就是扫描范围：整栏点击展开选课，右侧「重新扫描」独立成按钮。
          默认「全部课程」，选定某门课后只扫这一门，请求量从课程数降到 1。 */}
      <div className={`sign-strip${scopeOpen ? " is-open" : ""}`}>
        {platform === "chaoxing" ? (
          <button
            className="sign-strip-main"
            onClick={toggleScope}
            disabled={uid === null || scanning}
            aria-label="切换扫描范围"
            aria-expanded={scopeOpen}
          >
            <span className={`live-dot${scanning ? " is-scanning" : ""}`} />
            <span className="sign-scope-label">
              {scope.kind === "course" ? scope.course.name : "全部课程"}
            </span>
            <span className="scan-scope-caret">▾</span>
            <span className="sign-strip-time">
              {/* 引导放最前：文字再长也只截后面，首屏一定能看到这条提示 */}
              {!scanning && <span className="sign-strip-hint">点整栏切换 · </span>}
              {scanTimeText}
            </span>
          </button>
        ) : (
          <>
            <span className={`live-dot${scanning ? " is-scanning" : ""}`} />
            <span className="sign-strip-time">{scanTimeText}</span>
          </>
        )}

        {platform === "chaoxing" && uid !== null && (
          <button
            className="link sign-strip-scan"
            onClick={requestRescan}
            disabled={scanning}
          >
            {scanning ? "扫描中…" : "重新扫描"}
          </button>
        )}

        {scopeOpen && (
          <div className="scan-scope-panel">
            <button
              className={`scan-scope-item${scope.kind === "all" ? " on" : ""}`}
              onClick={() => pickScope({ kind: "all" })}
            >
              <span className="scan-scope-icon is-all">全</span>
              <span className="scan-scope-text">
                <span className="scan-scope-name">全部课程</span>
                <span className="scan-scope-sub">遍历所有未结课课程</span>
              </span>
            </button>

            {coursesLoading && <div className="scan-scope-hint">正在获取课程列表…</div>}
            {coursesError !== null && (
              <div className="scan-scope-hint is-error">{coursesError}</div>
            )}

            {(courses ?? [])
              .filter((c) => !c.ended)
              .map((c) => {
                const on =
                  scope.kind === "course" &&
                  scope.course.course_id === c.course_id &&
                  scope.course.class_id === c.class_id;
                return (
                  <button
                    key={`${c.course_id}-${c.class_id}`}
                    className={`scan-scope-item${on ? " on" : ""}`}
                    onClick={() => pickScope({ kind: "course", course: c })}
                  >
                    {c.image_url !== "" ? (
                      <img className="scan-scope-icon" src={c.image_url} alt="" loading="lazy" />
                    ) : (
                      <span className="scan-scope-icon">课</span>
                    )}
                    <span className="scan-scope-text">
                      <span className="scan-scope-name">{c.name}</span>
                      <span className="scan-scope-sub">{c.teacher || "未知教师"}</span>
                    </span>
                  </button>
                );
              })}

            {courses !== null && courses.filter((c) => !c.ended).length === 0 && (
              <div className="scan-scope-hint">没有可扫描的课程</div>
            )}
          </div>
        )}
      </div>

      {error !== null && (
        <div className="banner banner-error">
          <span>{error}</span>
          <button className="link" onClick={() => setError(null)}>
            知道了
          </button>
        </div>
      )}

      {issues.map((i) => (
        <div className="banner banner-warn" key={`${i.platform}-${i.uid}`}>
          {PLATFORM_LABEL[i.platform]}账号 {i.uid} 登录状态已过期（{i.reason}）
          ，该账号暂时收不到签到提醒，请回首页重新登录
        </div>
      ))}

      {platform === "chaoxing" && usable.length === 0 ? (
        <div className="empty">
          <p className="big-dot">◎</p>
          <p>还没有可用账号</p>
          <p className="hint">先回到首页扫描账号，再来这里</p>
        </div>
      ) : (
        <>
          {platform === "chaoxing" && usable.length > 1 && (
            <div className="account-meta sign-uid">
              {usable.map((a) => (
                <button
                  key={a.uid}
                  className={`chip${uid === a.uid ? " chip-ok" : ""}`}
                  onClick={() => setPickedUid(a.uid)}
                >
                  {a.uid}
                </button>
              ))}
            </div>
          )}

          <div className="sec-head">
            <h2 className="section-title">
              正在签到<span className="sec-num">{items.length}</span>
            </h2>
            <span>{PLATFORM_LABEL[platform]}</span>
          </div>

          {scanning && (
            <div className="scan-progress">
              <div className="bar">
                <div className="bar-fill" style={{ width: `${progress?.pct ?? 4}%` }} />
              </div>
              <p className="hint">{progress?.label ?? "正在获取课程列表…"}</p>
            </div>
          )}

          {/* 逐课程 / 逐活动的失败明细：签到已截止、地址解析失败等都在这里列出 */}
          {!scanning && failures.length > 0 && (
            <div className="banner banner-warn">
              <div>
                <div>{failures.length} 项扫描失败：</div>
                <ul className="fail-list">
                  {failures.slice(0, MAX_FAILURE_LINES).map((f) => (
                    <li key={f}>{f}</li>
                  ))}
                  {failures.length > MAX_FAILURE_LINES && (
                    <li>…另有 {failures.length - MAX_FAILURE_LINES} 项未展开</li>
                  )}
                </ul>
              </div>
            </div>
          )}

          {/* 位置修改：作用于系统定位，与签到活动无关，学习通页常驻 */}
          {locationOpsVisible && (
            <div className="ops ops-pinned">
              <div className="ops-head">
                <span className="ops-title">位置修改 · 操作台</span>
                <span
                  className={`ops-chip${
                    manual !== null || teacherAct !== null ? "" : " warn"
                  }`}
                >
                  {manual !== null
                    ? "手动位置生效中"
                    : teacherAct !== null
                      ? "使用教师位置"
                      : "未选点"}
                </span>
              </div>

              <div className="ops-row">
                <div className="ops-main">
                  <div className="ops-name">手动选点</div>
                  <div className="ops-sub">
                    {manual !== null
                      ? `${manual.address || "已选位置"}（${manual.lat.toFixed(5)}, ${manual.lng.toFixed(5)}）`
                      : "选点后优先生效，不需要等签到活动"}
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
                  <div className="ops-name">位置同步</div>
                  <div className="ops-sub">
                    {mocking && mockPoint !== null
                      ? `${sourceName}同步中 → ${mockPoint.lat.toFixed(5)}, ${mockPoint.lng.toFixed(5)}`
                      : manual !== null
                        ? android
                          ? "开启后所有 APP 的定位都会变成手动位置"
                          : "开启后青签内置浏览器里的网页会使用手动位置"
                        : teacherAct !== null
                          ? android
                            ? "开启后所有 APP 的定位都会变成教师位置"
                            : "开启后青签内置浏览器里的网页会使用教师位置"
                          : "没有教师位置：打开开关会先让你选点，确认后立即开启"}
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

              {/* 网络直发：与位置同步完全独立，写报文而不是写系统定位 */}
              <div className="ops-row">
                <div className="ops-main">
                  <div className="ops-name">网络直发</div>
                  <div className="ops-sub">
                    {directTarget === null || directTarget.kind !== "location"
                      ? "扫到位置签到活动后可用；不经过系统定位，也不会带上模拟标记"
                      : manual !== null
                        ? `发送手动位置 · ${manual.address || "已选位置"}（${manual.lat.toFixed(5)}, ${manual.lng.toFixed(5)}）`
                        : `发送教师位置 · ${directTarget.act.address || "教师位置"}`}
                  </div>
                  {directTarget !== null && directTarget.kind === "location" && (
                    <div className="ops-sub ops-target">
                      本次直发 → {directTarget.courseName || "未知课程"} ·{" "}
                      {directTarget.title}
                    </div>
                  )}
                </div>
                <div className="ops-actions">
                  <button
                    className="mini jade"
                    onClick={() => void sendDirect()}
                    disabled={
                      directing || directTarget === null || directTarget.kind !== "location"
                    }
                  >
                    {directing ? "发送中…" : "直发"}
                  </button>
                </div>
              </div>

              {direct !== null && (
                <p className="ops-tip">
                  {direct.ok ? "服务端已接受：" : "未通过："}
                  {direct.message}
                  {direct.attempts.length > 1 ? `（共尝试 ${direct.attempts.length} 次）` : ""}
                </p>
              )}

              <p className="ops-tip">
                {mocking
                  ? android
                    ? "坐标已写入系统定位，现在去学习通完成签到即可；结束后回来关闭开关。"
                    : "模拟坐标已生效：在青签内置浏览器里打开需要定位的网页即可；结束后回来关闭开关。"
                  : android
                    ? "位置同步写入的是系统定位，与哪节课、有没有签到都无关。"
                    : "PC 端模拟定位只作用于青签内置浏览器，不会改变学习通客户端的定位。"}
              </p>
            </div>
          )}

          {/* 位置注入中但不在学习通页（例如切到博思）：给一条全局状态，方便随时关掉 */}
          {mocking && !locationOpsVisible && (
            <div className="sync-live">
              <span className="live-dot" />
              <span className="sync-live-text">
                位置同步中
                {mockPoint !== null
                  ? ` → ${mockPoint.lat.toFixed(5)}, ${mockPoint.lng.toFixed(5)}`
                  : ""}
              </span>
              <button className="link" onClick={() => void stopSync()}>
                关闭
              </button>
            </div>
          )}

          {showEmpty && (
            <div className="empty">
              <p className="big-dot">✓</p>
              <p>当前没有进行中的签到</p>
              <p className="hint">
                {platform === "chaoxing"
                  ? scope.kind === "course"
                    ? `点「重新扫描」只查「${scope.course.name}」；点左侧范围可切回全部课程`
                    : "青签不会自动扫描：点「重新扫描」才会拉取本账号的签到活动"
                  : "老师发起签到后会自动出现在这里"}
              </p>
            </div>
          )}

          <div className="acts">
            {items.map((item, i) => {
              const signed =
                item.kind === "code" || item.kind === "other" ? item.notice.signed : false;
              return (
                <button
                  key={item.key}
                  className={`act${selectedKey === item.key ? " is-sel" : ""}`}
                  style={{ "--i": i } as CSSProperties}
                  onClick={() => void pick(item)}
                >
                  <span
                    className={`act-seal${
                      item.kind === "location"
                        ? ""
                        : item.kind === "gesture"
                          ? " act-seal-alt"
                          : item.kind === "code" || item.kind === "signcode"
                            ? " act-seal-code"
                            : " act-seal-other"
                    }`}
                  >
                    {item.kind === "location"
                      ? "位"
                      : item.kind === "gesture"
                        ? "手"
                        : item.kind === "code"
                          ? "码"
                          : item.kind === "signcode"
                            ? "验"
                            : "签"}
                  </span>
                  <span className="act-main">
                    <span className="act-course">{item.courseName || "未知课程"}</span>
                    <span className="act-sub">
                      {item.kind === "location"
                        ? `位置签到 · ${item.act.address || "教师位置"} · ${
                            item.act.accuracy <= 50
                              ? `楼栋级 ±${Math.round(item.act.accuracy)} 米`
                              : `地址推算 ±${Math.round(item.act.accuracy)} 米`
                          }`
                        : item.kind === "gesture"
                          ? `手势签到 · 编码 ${item.act.sign_code}`
                          : item.kind === "signcode"
                            ? `签到码签到 · ${item.act.sign_code || item.act.name_two || "去学习通查看"}`
                            : `${PLATFORM_LABEL[item.notice.platform]} · ${item.title}`}
                    </span>
                  </span>
                  <span className="act-side">
                    <span className={`status-pill ${signed ? "pill-end" : "pill-live"}`}>
                      {signed ? "已签到" : "待签到"}
                    </span>
                    <span className="act-hint">
                      {selectedKey === item.key ? "操作中" : "切换"}
                    </span>
                  </span>
                </button>
              );
            })}
          </div>

          {/* ---------- 手势签到操作台 ---------- */}
          {selected !== null && selected.kind === "gesture" && gesture !== null && (
            <div className="ops">
              <div className="ops-head">
                <span className="ops-title">手势签到 · 操作台</span>
                <span className="ops-code">{selected.act.sign_code}</span>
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
                    打开学习通里对应的签到页，按上面的顺序把九宫格画一遍即可；完成后回来关闭本页。
                  </p>
                </>
              )}
            </div>
          )}

          {/* ---------- 签到码签到操作台 ---------- */}
          {selected !== null && selected.kind === "signcode" && (
            <div className="ops">
              <div className="ops-head">
                <span className="ops-title">签到码签到 · 操作台</span>
                <span className={`ops-chip${selected.act.sign_code ? "" : " warn"}`}>
                  {selected.act.sign_code ? "已取到" : "未取到"}
                </span>
              </div>
              <p className="ops-course">
                {selected.courseName || "未知课程"} · {selected.title}
              </p>
              {selected.act.sign_code ? (
                <>
                  <div className="sign-code">{selected.act.sign_code}</div>
                  <p className="sign-code-note">
                    回学习通打开这次签到，输入上面的数字即可完成
                  </p>
                </>
              ) : (
                <p className="ops-tip ops-tip-top">
                  这次签到暂未下发数字码，请在学习通对应课程里查看；稍后重扫可能就取到了。
                </p>
              )}
            </div>
          )}

          {/* ---------- 博思签到码 ---------- */}
          {selected !== null && selected.kind === "code" && (
            <div className="ops">
              <div className="ops-head">
                <span className="ops-title">博思签到 · 签到码</span>
                <span className="ops-chip">
                  {selected.notice.account_name ?? `UID ${selected.uid}`}
                </span>
              </div>
              <p className="ops-course">
                {selected.courseName || "未知课程"} · {selected.title}
              </p>
              {(() => {
                const state = codeKey === null ? undefined : codes[codeKey];
                if (state === undefined || (state.value === null && state.error === null)) {
                  return <div className="spinner spinner-sm ops-spinner" />;
                }
                if (state.error !== null) {
                  return <p className="gesture-error">{state.error}</p>;
                }
                return (
                  <>
                    <div className="sign-code">{state.value}</div>
                    <p className="sign-code-note">这是老师本次签到生成的四位数字</p>
                  </>
                );
              })()}
            </div>
          )}

          {/* ---------- 扫描覆盖不到的签到类型 ---------- */}
          {selected !== null && selected.kind === "other" && (
            <div className="ops">
              <div className="ops-head">
                <span className="ops-title">其它签到</span>
                <span className="ops-chip warn">需手动完成</span>
              </div>
              <p className="ops-course">{selected.courseName || "未知课程"}</p>
              <p className="ops-tip ops-tip-top">
                这条签到不属于位置或手势类型（例如签到码、拍照签到），本页无法代签，
                请打开学习通对应课程手动完成。
              </p>
            </div>
          )}
        </>
      )}

      {/* 地图选点覆盖层：初始视野优先已选手选位置，其次教师位置（都传 GCJ02） */}
      {showMap && (
        <MapPicker
          initial={
            manual ??
            (location !== null
              ? { lat: location.act.gcjLat, lng: location.act.gcjLng }
              : { lat: 43.88, lng: 125.32 })
          }
          teacher={
            location !== null ? { lat: location.act.lat, lng: location.act.lng } : null
          }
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
