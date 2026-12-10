/**
 * HTML → PNG（纯前端光栅化）
 *
 * 为什么不在 Rust 做：Rust 侧没有浏览器引擎，纯 Rust 的 HTML 光栅化既重又不完整。
 * 这里借 WebView 自己的排版能力：把 HTML 塞进 SVG 的 `<foreignObject>`，
 * 作为 `<img>` 加载后画进 canvas，再导出 PNG。整个过程不依赖任何第三方库。
 *
 * 限制（都是 SVG 静态图像的硬约束，不是本实现的取舍）：
 * - 图片以 `img` 加载时会进入「静态模式」：不执行脚本、不加载外部资源，
 *   所以 HTML 里的远程图片/外链字体拿不到，样式必须写在文档内；
 * - 浮层、`position: fixed` 之类在 foreignObject 里没有意义。
 * 代码 + 运行结果这类纯文本内容不受影响。
 */

const XHTML_NS = "http://www.w3.org/1999/xhtml";
const SVG_NS = "http://www.w3.org/2000/svg";

/** Chromium 的 canvas 上限是 32767 边长 / 约 2.68 亿像素；这里取更保守的值，
 * 真正卡住的是 Android 上的内存：一张 2160×16000 的 RGBA 缓冲就要 138 MB。 */
const MAX_CANVAS_SIDE = 16_000;
const MAX_CANVAS_AREA = 40_000_000;

export interface PngRenderOptions {
  /**
   * 逻辑宽度（CSS px）。传 `"auto"`（默认）时先量内容的自然宽度再收缩：
   * 内容窄就窄，内容宽就宽，避免固定宽度在右侧留一大片空白。
   */
  width?: number | "auto";
  /** `"auto"` 时的宽度下限，默认 480 */
  minWidth?: number;
  /** `"auto"` 时的宽度上限，默认 1080 */
  maxWidth?: number;
  /** 导出倍率，默认 2；像素宽 = width * scale */
  scale?: number;
  /** 背景色，默认白：透明底在部分阅卷系统里会显示成黑色 */
  background?: string;
  /** 逻辑高度上限，超过直接报错；默认 8000 */
  maxHeight?: number;
}

/**
 * 把一段 HTML 渲染成 PNG 的 data URL
 *
 * HTML 片段会先挂到文档里量真实高度——`foreignObject` 不会自适应内容，
 * 必须在构造 SVG 前拿到确切尺寸。
 */
export async function htmlToPngDataUrl(
  html: string,
  opts: PngRenderOptions = {},
): Promise<string> {
  const scale = opts.scale ?? 2;
  const background = opts.background ?? "#ffffff";
  const maxHeight = opts.maxHeight ?? 8000;
  const minWidth = opts.minWidth ?? 480;
  const maxWidth = opts.maxWidth ?? 1080;
  if (scale <= 0) {
    throw new Error("PNG 尺寸参数非法：scale 必须大于 0");
  }

  const stage = document.createElement("div");
  stage.style.cssText = `box-sizing:border-box;background:${background};`;
  stage.innerHTML = html;

  // 放到视口外测量：不参与滚动、不闪屏，但仍是真实布局
  const holder = document.createElement("div");
  holder.style.cssText =
    "position:fixed;left:-20000px;top:0;width:0;height:0;overflow:visible;";
  holder.appendChild(stage);
  document.body.appendChild(holder);

  let width = 0;
  let height = 0;
  try {
    // 等一帧，让字体与布局稳定后再量
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));

    if (opts.width === undefined || opts.width === "auto") {
      // max-content = 完全不换行时的宽度，由最长的那一行决定
      stage.style.width = "max-content";
      const natural = Math.ceil(stage.getBoundingClientRect().width);
      width = Math.min(maxWidth, Math.max(minWidth, natural));
      // 收到上限后长行会折行，高度必须在这个宽度下重新量
      stage.style.width = `${width}px`;
    } else {
      width = opts.width;
      if (!(width > 0)) {
        throw new Error("PNG 尺寸参数非法：width 必须大于 0");
      }
      stage.style.width = `${width}px`;
    }
    // getBoundingClientRect 会强制重排，新宽度下的高度在这一行拿到
    height = Math.ceil(stage.getBoundingClientRect().height);
  } finally {
    holder.remove();
  }

  if (height <= 0) {
    throw new Error("HTML 没有渲染出高度：内容为空或被样式隐藏");
  }
  if (height > maxHeight) {
    throw new Error(`内容高度 ${height}px 超过上限 ${maxHeight}px，请拆分后再渲染`);
  }

  // XMLSerializer 输出的是 XML 安全的标签（<br />、转义后的 & <），
  // 正好满足 foreignObject 对 XHTML 的要求；外面再包一层显式命名空间的 div。
  const markup = new XMLSerializer().serializeToString(stage);
  const svg =
    `<svg xmlns="${SVG_NS}" width="${width}" height="${height}">` +
    `<foreignObject x="0" y="0" width="${width}" height="${height}">` +
    `<div xmlns="${XHTML_NS}" style="margin:0">${markup}</div>` +
    "</foreignObject></svg>";

  const image = new Image();
  image.decoding = "async";
  const loaded = new Promise<void>((resolve, reject) => {
    image.onload = () => resolve();
    image.onerror = () => reject(new Error("SVG 光栅化失败：WebView 无法把这段 HTML 画成图片"));
  });
  image.src = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
  await loaded;

  const canvasWidth = Math.round(width * scale);
  const canvasHeight = Math.round(height * scale);
  if (
    canvasWidth > MAX_CANVAS_SIDE ||
    canvasHeight > MAX_CANVAS_SIDE ||
    canvasWidth * canvasHeight > MAX_CANVAS_AREA
  ) {
    throw new Error(
      `导出尺寸 ${canvasWidth}×${canvasHeight} 超出 canvas 上限，请减少内容或降低倍率`,
    );
  }

  const canvas = document.createElement("canvas");
  canvas.width = canvasWidth;
  canvas.height = canvasHeight;
  const ctx = canvas.getContext("2d");
  if (!ctx) {
    throw new Error("无法取得 canvas 2d 上下文");
  }
  // 先铺底色：PNG 透明区域在阅卷端可能是黑底
  ctx.fillStyle = background;
  ctx.fillRect(0, 0, canvasWidth, canvasHeight);
  ctx.scale(scale, scale);
  ctx.drawImage(image, 0, 0, width, height);

  return canvas.toDataURL("image/png");
}
