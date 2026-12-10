/**
 * 安卓端画面渲染器：WebGL2 + 6 抽头 Lanczos3 分离式重采样。
 *
 * 为什么不能再用 canvas 2D 的 drawImage：那一层把解码帧原样画到「视频原始
 * 尺寸」的画布上，再由浏览器做一次缩放（默认双线性）。手机屏幕像素密度远
 * 高于 1080p，桌面文字被两次低质量缩放糊掉——两端分辨率不对等的体感全部
 * 来自这里。
 *
 * 这里把画布直接开在**屏幕物理像素**尺寸上，用两趟分离卷积把解码帧重采样
 * 到目标尺寸：
 *   1. 横向 pass：源图 → 中间纹理（目标宽 × 源高）
 *   2. 纵向 pass：中间纹理 → 画布（目标宽 × 目标高，并做上下翻转）
 * Lanczos3 的负瓣本身带轻微锐化，放大后的文字边缘比双三次更利落；
 * 缩小时把核按比例拉宽，让 6 个抽头覆盖更多源像素，抑制摩尔纹和锯齿。
 *
 * 硬约束：拿不到 WebGL2 直接抛错，由调用方显示给用户——不做「退回 2D」的
 * 静默降级，那会把清晰度问题藏起来。
 */

const VERT = `#version 300 es
void main() {
  // 全屏三角形，不需要顶点缓冲：id 0/1/2 → (0,0) (2,0) (0,2)
  vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
  gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}`;

const FRAG = `#version 300 es
precision highp float;

uniform sampler2D uSrc;
uniform vec2 uSrcSize;   // 本 pass 输入纹理尺寸
uniform vec2 uDstSize;   // 本 pass 输出尺寸
uniform vec2 uDir;       // 重采样方向：(1,0) 横向 / (0,1) 纵向

out vec4 outColor;

// Lanczos3 在 0.5 / 1.5 / 2.5 处的取值（窗口 = sin(pi*x)/(pi*x) * sin(pi*x/3)/(pi*x/3)）
const float K1 = 0.60792710;
const float K3 = -0.13509491;
const float K5 = 0.02431456;
// 6 抽头权重和，用于归一化
const float KSUM = 0.99429350;

void main() {
  vec2 ratio = uSrcSize / uDstSize;
  // 纵向 pass 负责把 WebGL 的自下而上坐标翻回视频的自上而下朝向
  vec2 frag = uDir.y > 0.5
    ? vec2(gl_FragCoord.x, uDstSize.y - gl_FragCoord.y)
    : gl_FragCoord.xy;
  vec2 center = frag * ratio;
  // 缩小时把核拉宽：6 个抽头覆盖的源像素范围随缩小倍数增长
  float stretch = max(1.0, dot(ratio, uDir));
  vec2 step = uDir * stretch;

  vec4 sum = vec4(0.0);
  sum += texture(uSrc, (center + step * -2.5) / uSrcSize) * K5;
  sum += texture(uSrc, (center + step * -1.5) / uSrcSize) * K3;
  sum += texture(uSrc, (center + step * -0.5) / uSrcSize) * K1;
  sum += texture(uSrc, (center + step *  0.5) / uSrcSize) * K1;
  sum += texture(uSrc, (center + step *  1.5) / uSrcSize) * K3;
  sum += texture(uSrc, (center + step *  2.5) / uSrcSize) * K5;
  outColor = vec4(max(sum.rgb / KSUM, 0.0), 1.0);
}`;

/** 画布后备的最大像素宽度：4K 手机屏再往上加没有收益，只会烧 GPU */
const MAX_BUFFER_WIDTH = 2560;

export class FrameRenderer {
  private gl: WebGL2RenderingContext;
  private canvas: HTMLCanvasElement;
  private program: WebGLProgram;
  private uSrc: WebGLUniformLocation;
  private uSrcSize: WebGLUniformLocation;
  private uDstSize: WebGLUniformLocation;
  private uDir: WebGLUniformLocation;
  private tex: WebGLTexture;
  private fbo: WebGLFramebuffer;
  private fboTex: WebGLTexture;
  private srcW = 0;
  private srcH = 0;
  private midW = 0;
  private midH = 0;

  constructor(canvas: HTMLCanvasElement) {
    this.canvas = canvas;
    const gl = canvas.getContext("webgl2", {
      alpha: false,
      antialias: false,
      depth: false,
      stencil: false,
      desynchronized: true,
      // 桌面静止时编码端不再产新帧，若不在合成后保留缓冲，画布会被浏览器
      // 清空成纯黑——用户看到的就是「连上了但画面一片黑」。代价是每帧多一次
      // 拷贝，对 1080p 手机端完全可接受。
      preserveDrawingBuffer: true,
    });
    if (!gl) {
      throw new Error("当前设备的 WebView 不支持 WebGL2，无法启用超分渲染");
    }
    this.gl = gl;

    const program = this.buildProgram(VERT, FRAG);
    const loc = (name: string) => {
      const l = gl.getUniformLocation(program, name);
      if (l === null) throw new Error(`超分着色器缺少 uniform: ${name}`);
      return l;
    };
    this.program = program;
    this.uSrc = loc("uSrc");
    this.uSrcSize = loc("uSrcSize");
    this.uDstSize = loc("uDstSize");
    this.uDir = loc("uDir");

    const tex = gl.createTexture();
    if (!tex) throw new Error("创建画面纹理失败");
    this.tex = tex;
    gl.bindTexture(gl.TEXTURE_2D, tex);
    // 抽头落在半像素位置上，线性过滤才是连续信号在该点的正确取值
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);

    const fbo = gl.createFramebuffer();
    const fboTex = gl.createTexture();
    if (!fbo || !fboTex) throw new Error("创建中间帧缓冲失败");
    this.fbo = fbo;
    this.fboTex = fboTex;
    gl.bindTexture(gl.TEXTURE_2D, fboTex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.bindTexture(gl.TEXTURE_2D, null);

    gl.disable(gl.BLEND);
    gl.disable(gl.DEPTH_TEST);
  }

  private buildProgram(vs: string, fs: string): WebGLProgram {
    const gl = this.gl;
    const compile = (type: number, source: string) => {
      const sh = gl.createShader(type);
      if (!sh) throw new Error("创建着色器失败");
      gl.shaderSource(sh, source);
      gl.compileShader(sh);
      if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) {
        const log = gl.getShaderInfoLog(sh) ?? "未知错误";
        gl.deleteShader(sh);
        throw new Error(`超分着色器编译失败: ${log}`);
      }
      return sh;
    };
    const v = compile(gl.VERTEX_SHADER, vs);
    const f = compile(gl.FRAGMENT_SHADER, fs);
    const p = gl.createProgram();
    if (!p) throw new Error("创建着色器程序失败");
    gl.attachShader(p, v);
    gl.attachShader(p, f);
    gl.linkProgram(p);
    gl.deleteShader(v);
    gl.deleteShader(f);
    if (!gl.getProgramParameter(p, gl.LINK_STATUS)) {
      const log = gl.getProgramInfoLog(p) ?? "未知错误";
      gl.deleteProgram(p);
      throw new Error(`超分着色器链接失败: ${log}`);
    }
    return p;
  }

  /**
   * 把一帧画到画布上：画布按舞台尺寸等比适配，后备缓冲取设备像素，
   * 保证每个物理像素都是重采样算出来的，而不是浏览器再缩放一次。
   */
  draw(frame: VideoFrame, stageW: number, stageH: number): void {
    const gl = this.gl;
    const vw = frame.displayWidth || frame.codedWidth;
    const vh = frame.displayHeight || frame.codedHeight;
    if (vw === 0 || vh === 0 || stageW <= 0 || stageH <= 0) return;

    // 等比适配舞台（contain）
    const fit = Math.min(stageW / vw, stageH / vh);
    const cssW = Math.max(1, Math.round(vw * fit));
    const cssH = Math.max(1, Math.round(vh * fit));
    const dpr = Math.min(window.devicePixelRatio || 1, 2.5);
    let bufW = Math.max(1, Math.round(cssW * dpr));
    let bufH = Math.max(1, Math.round(cssH * dpr));
    if (bufW > MAX_BUFFER_WIDTH) {
      bufH = Math.max(1, Math.round((bufH * MAX_BUFFER_WIDTH) / bufW));
      bufW = MAX_BUFFER_WIDTH;
    }
    if (this.canvas.width !== bufW || this.canvas.height !== bufH) {
      this.canvas.width = bufW;
      this.canvas.height = bufH;
    }
    this.canvas.style.width = `${cssW}px`;
    this.canvas.style.height = `${cssH}px`;

    // 上传解码帧（尺寸不变时走 texSubImage2D，避免每帧重建纹理）
    gl.bindTexture(gl.TEXTURE_2D, this.tex);
    if (this.srcW !== vw || this.srcH !== vh) {
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, frame);
      this.srcW = vw;
      this.srcH = vh;
    } else {
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, gl.RGBA, gl.UNSIGNED_BYTE, frame);
    }

    gl.useProgram(this.program);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this.tex);
    gl.uniform1i(this.uSrc, 0);
    gl.uniform2f(this.uSrcSize, vw, vh);

    // ---- 第一趟：横向 → 中间纹理（目标宽 × 源高）----
    this.ensureMid(bufW, vh);
    gl.bindFramebuffer(gl.FRAMEBUFFER, this.fbo);
    gl.viewport(0, 0, bufW, vh);
    gl.uniform2f(this.uDstSize, bufW, vh);
    gl.uniform2f(this.uDir, 1, 0);
    gl.drawArrays(gl.TRIANGLES, 0, 3);

    // ---- 第二趟：纵向 → 画布 ----
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.viewport(0, 0, bufW, bufH);
    gl.bindTexture(gl.TEXTURE_2D, this.fboTex);
    gl.uniform2f(this.uSrcSize, bufW, vh);
    gl.uniform2f(this.uDstSize, bufW, bufH);
    gl.uniform2f(this.uDir, 0, 1);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }

  private ensureMid(w: number, h: number) {
    if (this.midW === w && this.midH === h) return;
    const gl = this.gl;
    gl.bindTexture(gl.TEXTURE_2D, this.fboTex);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, w, h, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
    this.midW = w;
    this.midH = h;
    gl.bindFramebuffer(gl.FRAMEBUFFER, this.fbo);
    gl.framebufferTexture2D(
      gl.FRAMEBUFFER,
      gl.COLOR_ATTACHMENT0,
      gl.TEXTURE_2D,
      this.fboTex,
      0,
    );
    const status = gl.checkFramebufferStatus(gl.FRAMEBUFFER);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    if (status !== gl.FRAMEBUFFER_COMPLETE) {
      throw new Error(`超分中间帧缓冲不可用 (0x${status.toString(16)})`);
    }
  }

  dispose() {
    const gl = this.gl;
    gl.deleteTexture(this.tex);
    gl.deleteTexture(this.fboTex);
    gl.deleteFramebuffer(this.fbo);
    gl.deleteProgram(this.program);
    // WebGL2 没有显式销毁上下文，交还 GC；把引用断掉即可
  }
}
