import { isAndroidClient } from "../api";
import { useCallback, useEffect, useRef, useState } from "react";
import type {
  MouseEvent as ReactMouseEvent,
  PointerEvent as ReactPointerEvent,
  ReactNode,
  WheelEvent as ReactWheelEvent,
} from "react";
import type {
  XiaoyuanBundle,
  XiaoyuanConvertResult,
  XiaoyuanPageInfo,
  XiaoyuanPageRects,
} from "./xiaoyuanApi";
import {
  xiaoyuanSetOrientation,
  xiaoyuanConvert,
  xiaoyuanSavePdf,
  xiaoyuanPageImage,
  xiaoyuanParse,
  xiaoyuanPickDocument,
  xiaoyuanPreviewImage,
} from "./xiaoyuanApi";
import "./xiaoyuan.css";

interface Props {
  onBack: () => void;
}

type Mode = "positive" | "negative" | "exclude";
/** 正/反选互斥，二者只能有一个；错别字禁区独立，可与任一选择同时存在 */
type SelectMode = Exclude<Mode, "exclude">;
/** PDF 点坐标 [x0, y0, x1, y1] */
type Rect = [number, number, number, number];

const MODE_HINT: Record<Mode, string> = {
  positive: "正选：玉绿框内的文字手写化，框外保持原稿",
  negative: "反选：朱砂框内保持原稿，框外全部手写化",
  exclude: "错别字禁区：靛蓝图内不出现涂改错字，可与正选/反选同时框选",
};

const MODE_NAME: Record<Mode, string> = {
  positive: "正选",
  negative: "反选",
  exclude: "错别字禁区",
};

const MIN_DRAG = 6;

/** 默认参数：一篇文章约 5 处涂改；整齐度 30%（略手抖，不算凌乱） */
const DEFAULT_NOISE = 5;
const DEFAULT_NEATNESS = 0.3;
const MAX_NOISE = 60;
/** 观感参数默认都取最低：对比度/浸蚀为 0 时保持当前墨色与笔画 */
const DEFAULT_CONTRAST = 0;
const DEFAULT_BLEED = 0;
/** 字库 1 = 原有合成字库，2 = 手写字库；默认用手写 */
const DEFAULT_LIBRARY = 2;

/**
 * 按可用区域等比铺满：纸张尺寸跟随窗口/面板变化重新计算，
 * 不是让图片按自然尺寸无限撑高页面。
 */
function FittedPage({
  page,
  src,
  alt,
  children,
}: {
  page: XiaoyuanPageInfo;
  src: string;
  alt: string;
  children?: ReactNode;
}) {
  const boxRef = useRef<HTMLDivElement | null>(null);
  const [size, setSize] = useState<{ width: number; height: number } | null>(null);

  useEffect(() => {
    const box = boxRef.current;
    if (box === null) return;
    const update = () => {
      const rect = box.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return;
      const aspect = page.width_pt / page.height_pt;
      let width = rect.width;
      let height = width / aspect;
      if (height > rect.height) {
        height = rect.height;
        width = height * aspect;
      }
      setSize({
        width: Math.max(1, Math.floor(width)),
        height: Math.max(1, Math.floor(height)),
      });
    };
    update();
    const observer = new ResizeObserver(update);
    observer.observe(box);
    return () => observer.disconnect();
  }, [page.width_pt, page.height_pt]);

  return (
    <div className="xy-fit" ref={boxRef}>
      {size !== null && (
        <div className="xy-paper" style={{ width: size.width, height: size.height }}>
          <img src={src} alt={alt} />
          {children}
        </div>
      )}
    </div>
  );
}

/** 大图预览弹窗：适配窗口大小，支持缩放与翻页（Esc 关闭，左右方向键翻页）。 */
function PreviewDialog({
  kind,
  pages,
  initialPage,
  loadImage,
  onClose,
}: {
  kind: "source" | "result";
  pages: XiaoyuanPageInfo[];
  initialPage: number;
  loadImage: (page: number) => Promise<string>;
  onClose: () => void;
}) {
  const title = kind === "source" ? "原稿预览" : "手写稿预览";
  const [index, setIndex] = useState(initialPage);
  const [loaded, setLoaded] = useState<{ page: number; url: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [zoom, setZoom] = useState(1);
  const stageRef = useRef<HTMLDivElement | null>(null);
  const [fit, setFit] = useState<{ width: number; height: number } | null>(null);
  const page = pages[index] ?? pages[0];
  const last = pages.length - 1;
  // 只认「当前页」的图，翻页途中不会闪回上一页
  const src = loaded !== null && loaded.page === index + 1 ? loaded.url : null;

  const step = (delta: number) =>
    setIndex((current) => Math.min(last, Math.max(0, current + delta)));

  // 当前页按需加载（与主界面共用缓存，翻过的页不再走 IPC）
  useEffect(() => {
    let alive = true;
    setError(null);
    void loadImage(index + 1)
      .then((url) => {
        if (alive) setLoaded({ page: index + 1, url });
      })
      .catch((e) => {
        if (alive) setError(String(e));
      });
    return () => {
      alive = false;
    };
  }, [index, loadImage]);

  // 1x 尺寸 = 舞台可用区域等比适配；放大时按倍数乘上去，舞台可滚动
  useEffect(() => {
    const stage = stageRef.current;
    if (stage === null) return;
    const update = () => {
      const rect = stage.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return;
      const aspect = page.width_pt / page.height_pt;
      let width = rect.width - 28;
      let height = width / aspect;
      if (height > rect.height - 28) {
        height = rect.height - 28;
        width = height * aspect;
      }
      setFit({
        width: Math.max(1, Math.floor(width)),
        height: Math.max(1, Math.floor(height)),
      });
    };
    update();
    const observer = new ResizeObserver(update);
    observer.observe(stage);
    return () => observer.disconnect();
  }, [page.width_pt, page.height_pt]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        onClose();
      } else if (event.key === "ArrowLeft") {
        setIndex((current) => Math.max(0, current - 1));
      } else if (event.key === "ArrowRight") {
        setIndex((current) => Math.min(last, current + 1));
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose, last]);

  return (
    <div className="xy-viewer" role="dialog" aria-modal="true" aria-label={title}>
      <div className="xy-viewer-card">
        <div className="xy-viewer-head">
          <span className="xy-viewer-title">{title}</span>
          <div className="xy-pager">
            <button type="button" aria-label="上一页" disabled={index === 0} onClick={() => step(-1)}>
              ‹
            </button>
            <span>
              第 {index + 1} / {pages.length} 页
            </span>
            <button
              type="button"
              aria-label="下一页"
              disabled={index >= last}
              onClick={() => step(1)}
            >
              ›
            </button>
          </div>
          <div className="xy-viewer-tools">
            <button
              type="button"
              className="xy-ghost"
              disabled={zoom <= 1}
              onClick={() => setZoom((value) => Math.max(1, Math.round((value - 0.5) * 10) / 10))}
            >
              −
            </button>
            <button type="button" className="xy-ghost" onClick={() => setZoom(1)}>
              {Math.round(zoom * 100)}%
            </button>
            <button
              type="button"
              className="xy-ghost"
              disabled={zoom >= 4}
              onClick={() => setZoom((value) => Math.min(4, Math.round((value + 0.5) * 10) / 10))}
            >
              ＋
            </button>
          </div>
          <button type="button" className="xy-modal-close" aria-label="关闭" onClick={onClose}>
            ×
          </button>
        </div>
        <div className="xy-viewer-stage" ref={stageRef}>
          {error !== null ? (
            <p className="xy-error">{error}</p>
          ) : src === null ? (
            <span className="xy-viewer-hint">加载中…</span>
          ) : (
            fit !== null && (
              <div
                className="xy-viewer-paper"
                style={{
                  width: Math.round(fit.width * zoom),
                  height: Math.round(fit.height * zoom),
                }}
              >
                <img src={src} alt={title} />
              </div>
            )
          )}
        </div>
      </div>
    </div>
  );
}

export default function XiaoyuanWrite({ onBack }: Props) {
  const [bundle, setBundle] = useState<XiaoyuanBundle | null>(null);
  const [mode, setMode] = useState<Mode>("positive");
  const [pageIndex, setPageIndex] = useState(0);
  const [pageImages, setPageImages] = useState<Record<number, string>>({});
  const [previewImages, setPreviewImages] = useState<Record<number, string>>({});
  const [selections, setSelections] = useState<Record<number, Rect[]>>({});
  // selections 属于正选还是反选（两表互斥，用一次记录避免切到禁区后丢失归属）
  const [selectionKind, setSelectionKind] = useState<SelectMode>("positive");
  // 错别字禁区：独立表，可与正/反选同时存在
  const [exclusions, setExclusions] = useState<Record<number, Rect[]>>({});
  const [draft, setDraft] = useState<Rect | null>(null);
  const [parsing, setParsing] = useState(false);
  const [converting, setConverting] = useState(false);
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState<string | null>(null);
  const [result, setResult] = useState<XiaoyuanConvertResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  // 手写文章参数：涂改次数 + 整齐度（0 整齐 ~ 1 凌乱）
  const [showParams, setShowParams] = useState(false);
  const [noiseFrequency, setNoiseFrequency] = useState(DEFAULT_NOISE);
  const [neatness, setNeatness] = useState(DEFAULT_NEATNESS);
  // 观感：对比度（墨色浓度）、墨水浸蚀（字缘渗出）
  const [contrast, setContrast] = useState(DEFAULT_CONTRAST);
  const [bleed, setBleed] = useState(DEFAULT_BLEED);
  // 字库选择：1=原合成字库，2=手写字库
  const [library, setLibrary] = useState(DEFAULT_LIBRARY);
  // 大图预览弹窗：source=原稿，result=手写稿
  const [viewer, setViewer] = useState<null | "source" | "result">(null);

  const overlayRef = useRef<HTMLDivElement | null>(null);
  const dragRef = useRef<{ x: number; y: number } | null>(null);

  // 安卓端是左右两栏（原稿框选 + 参数），竖屏会把画布压扁；
  // 进入页面锁横屏，退出时交还系统自动旋转。
  useEffect(() => {
    if (!isAndroidClient()) return;
    void xiaoyuanSetOrientation("landscape").catch(() => {});
    return () => {
      void xiaoyuanSetOrientation("portrait").catch(() => {});
    };
  }, []);

  const page = bundle?.pages[pageIndex] ?? null;
  const pageNo = pageIndex + 1;
  const pageRects =
    mode === "exclude" ? exclusions[pageNo] ?? [] : selections[pageNo] ?? [];

  // 页面栅格按需加载并缓存：翻回已看过的页不再走 IPC
  useEffect(() => {
    if (bundle === null || pageImages[pageNo] !== undefined) return;
    let alive = true;
    void xiaoyuanPageImage(bundle.bundle_dir, pageNo)
      .then((url) => {
        if (alive) setPageImages((prev) => ({ ...prev, [pageNo]: url }));
      })
      .catch((e) => {
        if (alive) setError(String(e));
      });
    return () => {
      alive = false;
    };
  }, [bundle, pageNo, pageImages]);

  // 转换完成后的预览也按页缓存
  useEffect(() => {
    if (bundle === null || result === null || previewImages[pageNo] !== undefined) return;
    let alive = true;
    void xiaoyuanPreviewImage(bundle.bundle_dir, pageNo)
      .then((url) => {
        if (alive) setPreviewImages((prev) => ({ ...prev, [pageNo]: url }));
      })
      .catch((e) => {
        if (alive) setError(String(e));
      });
    return () => {
      alive = false;
    };
  }, [bundle, pageNo, previewImages, result]);

  // 大图预览的取图：优先用已缓存的，翻到未加载的页再走 IPC 并回填缓存
  const loadPageImage = useCallback(
    async (pageNumber: number) => {
      const cached = pageImages[pageNumber];
      if (cached !== undefined) return cached;
      if (bundle === null) throw new Error("还没有导入文档");
      const url = await xiaoyuanPageImage(bundle.bundle_dir, pageNumber);
      setPageImages((prev) => ({ ...prev, [pageNumber]: url }));
      return url;
    },
    [bundle, pageImages],
  );

  const loadPreviewImage = useCallback(
    async (pageNumber: number) => {
      const cached = previewImages[pageNumber];
      if (cached !== undefined) return cached;
      if (bundle === null) throw new Error("还没有导入文档");
      const url = await xiaoyuanPreviewImage(bundle.bundle_dir, pageNumber);
      setPreviewImages((prev) => ({ ...prev, [pageNumber]: url }));
      return url;
    },
    [bundle, previewImages],
  );

  const importDocument = async () => {
    setError(null);
    try {
      const path = await xiaoyuanPickDocument();
      if (path === null) return;
      setParsing(true);
      const next = await xiaoyuanParse(path);
      setBundle(next);
      setPageIndex(0);
      setSelections({});
      setSelectionKind("positive");
      setExclusions({});
      setPageImages({});
      setPreviewImages({});
      setResult(null);
      setDraft(null);
      setSaved(null);
      setViewer(null);
    } catch (e) {
      setError(String(e));
    } finally {
      setParsing(false);
    }
  };

  const switchMode = (next: Mode) => {
    if (next === mode) return;
    // 正选/反选互斥：在两表之间切换时清掉已画的框；切进/切出禁区都不动它们
    if (next !== "exclude" && mode !== "exclude") {
      setSelections({});
      setSelectionKind(next);
    }
    setMode(next);
    setDraft(null);
  };

  const pointOf = useCallback((event: { clientX: number; clientY: number }) => {
    const box = overlayRef.current?.getBoundingClientRect();
    if (box === undefined || box.width <= 0) return null;
    return {
      x: event.clientX - box.left,
      y: event.clientY - box.top,
      width: box.width,
      height: box.height,
    };
  }, []);

  const onPointerDown = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (event.button !== 0 || page === null) return;
    const point = pointOf(event);
    if (point === null) return;
    dragRef.current = { x: point.x, y: point.y };
    setDraft([point.x, point.y, point.x, point.y]);
    event.currentTarget.setPointerCapture(event.pointerId);
  };

  const onPointerMove = (event: ReactPointerEvent<HTMLDivElement>) => {
    const start = dragRef.current;
    if (start === null) return;
    const point = pointOf(event);
    if (point === null) return;
    setDraft([start.x, start.y, point.x, point.y]);
  };

  const onPointerUp = (event: ReactPointerEvent<HTMLDivElement>) => {
    const start = dragRef.current;
    dragRef.current = null;
    setDraft(null);
    if (start === null || page === null) return;
    const point = pointOf(event);
    if (point === null) return;
    const width = Math.abs(point.x - start.x);
    const height = Math.abs(point.y - start.y);
    if (width < MIN_DRAG || height < MIN_DRAG) return;

    // CSS 像素 → PDF 点：显示宽度与页面点宽成比例
    const scale = page.width_pt / point.width;
    const clamp = (value: number, max: number) => Math.min(max, Math.max(0, value));
    const rect: Rect = [
      clamp(Math.min(start.x, point.x) * scale, page.width_pt),
      clamp(Math.min(start.y, point.y) * scale, page.height_pt),
      clamp(Math.max(start.x, point.x) * scale, page.width_pt),
      clamp(Math.max(start.y, point.y) * scale, page.height_pt),
    ];
    if (mode === "exclude") {
      setExclusions((prev) => ({ ...prev, [pageNo]: [...(prev[pageNo] ?? []), rect] }));
    } else {
      setSelectionKind(mode);
      setSelections((prev) => ({ ...prev, [pageNo]: [...(prev[pageNo] ?? []), rect] }));
    }
  };

  const onPointerCancel = () => {
    dragRef.current = null;
    setDraft(null);
  };

  const onContextMenu = (event: ReactMouseEvent<HTMLDivElement>) => {
    event.preventDefault();
    if (page === null) return;
    const point = pointOf(event);
    if (point === null) return;
    const scale = page.width_pt / point.width;
    const x = point.x * scale;
    const y = point.y * scale;
    const setActive = mode === "exclude" ? setExclusions : setSelections;
    setActive((prev) => {
      const rects = [...(prev[pageNo] ?? [])];
      for (let index = rects.length - 1; index >= 0; index -= 1) {
        const rect = rects[index];
        if (x >= rect[0] && x <= rect[2] && y >= rect[1] && y <= rect[3]) {
          rects.splice(index, 1);
          break;
        }
      }
      return { ...prev, [pageNo]: rects };
    });
  };

  const stepPage = (delta: number) => {
    if (bundle === null) return;
    setPageIndex((current) => {
      const next = Math.min(bundle.pages.length - 1, Math.max(0, current + delta));
      return next;
    });
    setDraft(null);
  };

  // 滚轮翻页：滚轮事件很密，300ms 内只认一次，避免一划跳好几页
  const wheelLock = useRef(0);
  const onWheel = (event: ReactWheelEvent<HTMLDivElement>) => {
    if (bundle === null || parsing) return;
    if (Math.abs(event.deltaY) < 4) return;
    const now = Date.now();
    if (now - wheelLock.current < 300) return;
    wheelLock.current = now;
    stepPage(event.deltaY > 0 ? 1 : -1);
  };

  const runConvert = async () => {
    if (bundle === null) return;
    setError(null);
    setConverting(true);
    setResult(null);
    setSaved(null);
    try {
      const pages: XiaoyuanPageRects[] = Object.entries(selections)
        .map(([number, rects]) => ({ page: Number(number), rects }))
        .filter((entry) => entry.rects.length > 0);
      const excludePages: XiaoyuanPageRects[] = Object.entries(exclusions)
        .map(([number, rects]) => ({ page: Number(number), rects }))
        .filter((entry) => entry.rects.length > 0);
      // 禁区和当前选中的绘制模式无关：正/反选归属记在 selectionKind 上
      const positive = selectionKind === "positive" ? pages : [];
      const negative = selectionKind === "negative" ? pages : [];
      const stats = await xiaoyuanConvert(
        bundle.bundle_dir,
        positive,
        negative,
        excludePages,
        noiseFrequency,
        neatness,
        contrast / 100,
        bleed / 100,
        library,
      );
      setResult(stats);
      setPreviewImages({});
      const url = await xiaoyuanPreviewImage(bundle.bundle_dir, pageNo);
      setPreviewImages({ [pageNo]: url });
    } catch (e) {
      setError(String(e));
    } finally {
      setConverting(false);
    }
  };

  const exportPdf = async () => {
    if (bundle === null) return;
    setError(null);
    setSaving(true);
    try {
      const path = await xiaoyuanSavePdf(bundle.bundle_dir);
      if (path !== null) setSaved(path);
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  };

  const status = converting ? "running" : result !== null ? "done" : "idle";
  const statusText = converting ? "生成中…" : result !== null ? "已完成" : "待执行";
  const totalRectPages = Object.values(selections).filter((rects) => rects.length > 0).length;
  const totalExclusions = Object.values(exclusions).reduce(
    (sum, rects) => sum + rects.length,
    0,
  );

  return (
    <div className="xy-page">
      <div className="xy-head">
        <button type="button" className="xy-back" onClick={onBack} aria-label="返回工具列表">
          ‹
        </button>
        <div className="xy-title">
          <h1>校园撰写</h1>
          <p>文档 → 手写稿 PDF · 先导入，再在左栏框选</p>
        </div>
        <div className="xy-head-right">
          <div className="xy-seg" role="group" aria-label="选择模式">
            <button
              type="button"
              data-mode="positive"
              className={mode === "positive" ? "on" : ""}
              onClick={() => switchMode("positive")}
            >
              <span className="xy-dot" />
              正选
            </button>
            <button
              type="button"
              data-mode="negative"
              className={mode === "negative" ? "on" : ""}
              onClick={() => switchMode("negative")}
            >
              <span className="xy-dot" />
              反选
            </button>
            <button
              type="button"
              data-mode="exclude"
              className={mode === "exclude" ? "on" : ""}
              onClick={() => switchMode("exclude")}
            >
              <span className="xy-dot" />
              错别字禁区
            </button>
          </div>
          <button
            type="button"
            className="xy-ghost"
            onClick={() => setShowParams(true)}
          >
            文章参数
          </button>
          <button
            type="button"
            className="xy-primary"
            disabled={bundle === null || converting}
            onClick={() => void runConvert()}
          >
            {converting ? "生成中…" : "执行转写"}
          </button>
        </div>
      </div>

      <p className="xy-hint">{MODE_HINT[mode]}</p>
      {error !== null && <p className="xy-error">{error}</p>}

      <div className="xy-panes" onWheel={onWheel}>
        <section className="xy-pane">
          <div className="xy-pane-head">
            <span className="xy-pane-title">原稿</span>
            <button
              type="button"
              className="xy-ghost"
              disabled={parsing}
              onClick={() => void importDocument()}
            >
              {parsing ? "解析中…" : "导入文档"}
            </button>
            <span className="xy-filename">{bundle?.source || "未导入"}</span>
            <div className="xy-pager">
              <button
                type="button"
                aria-label="上一页"
                disabled={bundle === null || pageIndex === 0}
                onClick={() => stepPage(-1)}
              >
                ‹
              </button>
              <span>
                第 {bundle === null ? 0 : pageNo} / {bundle?.pages.length ?? 0} 页
              </span>
              <button
                type="button"
                aria-label="下一页"
                disabled={bundle === null || pageIndex >= bundle.pages.length - 1}
                onClick={() => stepPage(1)}
              >
                ›
              </button>
            </div>
          </div>

          <div className="xy-canvas">
            <button
              type="button"
              className="xy-fab"
              disabled={bundle === null || parsing}
              onClick={() => setViewer("source")}
            >
              预览
            </button>
            {page !== null && pageImages[pageNo] !== undefined ? (
              <FittedPage page={page} src={pageImages[pageNo]} alt={`第 ${pageNo} 页原稿`}>
                <div
                  ref={overlayRef}
                  className="xy-overlay"
                  onPointerDown={onPointerDown}
                  onPointerMove={onPointerMove}
                  onPointerUp={onPointerUp}
                  onPointerCancel={onPointerCancel}
                  onContextMenu={onContextMenu}
                >
                  {(selections[pageNo] ?? []).map((rect, index) => (
                    <div
                      key={`sel-${pageNo}-${index}`}
                      className={`xy-sel${selectionKind === "negative" ? " neg" : ""}`}
                      style={{
                        left: `${(rect[0] / page.width_pt) * 100}%`,
                        top: `${(rect[1] / page.height_pt) * 100}%`,
                        width: `${((rect[2] - rect[0]) / page.width_pt) * 100}%`,
                        height: `${((rect[3] - rect[1]) / page.height_pt) * 100}%`,
                      }}
                    />
                  ))}
                  {(exclusions[pageNo] ?? []).map((rect, index) => (
                    <div
                      key={`exc-${pageNo}-${index}`}
                      className="xy-sel exclude"
                      style={{
                        left: `${(rect[0] / page.width_pt) * 100}%`,
                        top: `${(rect[1] / page.height_pt) * 100}%`,
                        width: `${((rect[2] - rect[0]) / page.width_pt) * 100}%`,
                        height: `${((rect[3] - rect[1]) / page.height_pt) * 100}%`,
                      }}
                    />
                  ))}
                  {draft !== null && (
                    <div
                      className={`xy-sel draft${mode === "negative" ? " neg" : ""}${
                        mode === "exclude" ? " exclude" : ""
                      }`}
                      style={{
                        left: `${Math.min(draft[0], draft[2])}px`,
                        top: `${Math.min(draft[1], draft[3])}px`,
                        width: `${Math.abs(draft[2] - draft[0])}px`,
                        height: `${Math.abs(draft[3] - draft[1])}px`,
                      }}
                    />
                  )}
                </div>
              </FittedPage>
            ) : parsing ? null : (
              <div className="xy-empty">
                <strong>还没有导入文档</strong>
                <span>支持 docx / doc / rtf / odt / txt / wps / pdf。导入后左栏显示解析出的原稿页面。</span>
              </div>
            )}
            {parsing && (
              <div className="xy-loading" role="status" aria-live="polite">
                <span className="xy-spinner" />
                <span>解析中…</span>
              </div>
            )}
          </div>

          <div className="xy-foot">
            <span>
              模式 <b>{MODE_NAME[mode]}</b> · 本页选区 <b>{pageRects.length}</b> 个 · 共{" "}
              <b>{totalRectPages}</b> 页有框 · 禁区 <b>{totalExclusions}</b> 个
            </span>
            <span>拖拽框选 · 右键删框 · 滚轮翻页</span>
          </div>
        </section>

        <section className="xy-pane">
          <div className="xy-pane-head">
            <span className={`xy-badge ${status}`}>{statusText}</span>
            <span className="xy-pane-title">手写稿预览</span>
            <button
              type="button"
              className="xy-ghost"
              style={{ marginLeft: "auto" }}
              disabled={result === null || saving}
              onClick={() => void exportPdf()}
            >
              {saving ? "保存中…" : "导出 PDF"}
            </button>
          </div>

          <div className="xy-canvas">
            <button
              type="button"
              className="xy-fab"
              disabled={result === null}
              onClick={() => setViewer("result")}
            >
              预览
            </button>
            {result !== null && previewImages[pageNo] !== undefined && page !== null ? (
              <FittedPage page={page} src={previewImages[pageNo]} alt={`第 ${pageNo} 页手写稿`} />
            ) : converting ? null : (
              <div className="xy-empty">
                <strong>{result === null ? "等待转写" : "正在准备预览…"}</strong>
                <span>
                  {result === null
                    ? "框选完成后点「执行转写」，这里显示手写化后的页面。"
                    : "正在读取转换结果。"}
                </span>
              </div>
            )}
            {converting && (
              <div className="xy-loading" role="status" aria-live="polite">
                <span className="xy-spinner" />
                <span>生成中…</span>
              </div>
            )}
          </div>

          <div className="xy-foot">
            {result !== null ? (
              <span>
                手写 <b>{result.handwritten_lines}</b> 行 · 保留{" "}
                <b>{result.kept_lines}</b> 行{result.full_document ? " · 全文手写" : ""}
                {result.missing_chars > 0 ? ` · 缺字 ${result.missing_chars}` : ""}
                {result.noise_marks > 0 ? ` · 涂改 ${result.noise_marks} 处` : ""}
              </span>
            ) : (
              <span>保留区与原件逐像素一致</span>
            )}
            <span title={saved ?? undefined} style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
              {saved !== null ? `已保存：${saved}` : "手写体由笔画库拼装"}
            </span>
          </div>
        </section>
      </div>

      {viewer !== null && bundle !== null && (
        <PreviewDialog
          kind={viewer}
          pages={bundle.pages}
          initialPage={pageIndex}
          loadImage={viewer === "source" ? loadPageImage : loadPreviewImage}
          onClose={() => setViewer(null)}
        />
      )}

      {showParams && (
        <div className="xy-modal" role="dialog" aria-modal="true" aria-label="手写文章参数">
          <div className="xy-modal-card">
            <div className="xy-modal-head">
              <h2>手写文章参数</h2>
              <button
                type="button"
                className="xy-modal-close"
                aria-label="关闭"
                onClick={() => setShowParams(false)}
              >
                ×
              </button>
            </div>

            <div className="xy-field">
              <div className="xy-field-head">
                <span>字库</span>
                <b>{library === 2 ? "手写字库" : "合成字库"}</b>
              </div>
              <div className="xy-choice">
                <button
                  type="button"
                  className={library === 1 ? "on" : ""}
                  onClick={() => setLibrary(1)}
                >
                  字库 1
                </button>
                <button
                  type="button"
                  className={library === 2 ? "on" : ""}
                  onClick={() => setLibrary(2)}
                >
                  字库 2（默认）
                </button>
              </div>
            </div>

            <div className="xy-field">
              <div className="xy-field-head">
                <span>涂改程度</span>
                <b>{noiseFrequency === 0 ? "无涂改" : `约 ${noiseFrequency} 处`}</b>
              </div>
              <input
                className="xy-range"
                type="range"
                min={0}
                max={MAX_NOISE}
                step={1}
                value={noiseFrequency}
                onChange={(e) => setNoiseFrequency(Number(e.target.value))}
              />
              <div className="xy-scale">
                <span>无涂改</span>
                <span>整篇约 5 处（推荐）</span>
                <span>乱涂乱画</span>
              </div>
            </div>

            <div className="xy-field">
              <div className="xy-field-head">
                <span>整齐度</span>
                <b>
                  {neatness <= 0.15
                    ? "整齐"
                    : neatness >= 0.85
                      ? "凌乱"
                      : `${Math.round(neatness * 100)}%`}
                </b>
              </div>
              <input
                className="xy-range"
                type="range"
                min={0}
                max={100}
                step={5}
                value={Math.round(neatness * 100)}
                onChange={(e) => setNeatness(Number(e.target.value) / 100)}
              />
              <div className="xy-scale">
                <span>整齐</span>
                <span>略有手抖</span>
                <span>凌乱</span>
              </div>
            </div>

            <div className="xy-field">
              <div className="xy-field-head">
                <span>文字对比度</span>
                <b>{contrast}%</b>
              </div>
              <input
                className="xy-range"
                type="range"
                min={0}
                max={100}
                step={5}
                value={contrast}
                onChange={(e) => setContrast(Number(e.target.value))}
              />
              <div className="xy-scale">
                <span>淡墨</span>
                <span>适中</span>
                <span>浓黑</span>
              </div>
            </div>

            <div className="xy-field">
              <div className="xy-field-head">
                <span>墨水浸蚀</span>
                <b>{bleed}%</b>
              </div>
              <input
                className="xy-range"
                type="range"
                min={0}
                max={100}
                step={5}
                value={bleed}
                onChange={(e) => setBleed(Number(e.target.value))}
              />
              <div className="xy-scale">
                <span>干净</span>
                <span>轻微洇墨</span>
                <span>严重洇墨</span>
              </div>
            </div>

            <p className="xy-modal-note">
              涂改使用独立脏字库（字 + 7~8 道涂鸦痕迹），与文字字库分开存放；整齐度影响
              每个字的旋转与位移幅度，越高越像随手写。对比度/浸蚀为最低时保持基础墨色，
              往右依次更浓、更洇。左栏的「错别字禁区」框内不会出现涂改。
            </p>

            <div className="xy-modal-actions">
              <button
                type="button"
                className="xy-ghost"
                onClick={() => {
                  setNoiseFrequency(DEFAULT_NOISE);
                  setNeatness(DEFAULT_NEATNESS);
                  setContrast(DEFAULT_CONTRAST);
                  setBleed(DEFAULT_BLEED);
                }}
              >
                恢复默认
              </button>
              <button
                type="button"
                className="xy-primary"
                onClick={() => setShowParams(false)}
              >
                完成
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
