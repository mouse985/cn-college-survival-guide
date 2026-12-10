//! 注入 WebView2 的脚本文本。
//!
//! 这些常量只被 Windows 端窗口构建与页面写回原语引用；集中在独立文件里，
//! 便于按用途查找与比对，也不让业务代码被大段 JS 淹掉。

pub(crate) const DESKTOP_UA_JS: &str = r#"
(function () {
  if (window.__qqUaPatch) return;
  window.__qqUaPatch = true;
  var UA = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
  function def(obj, key, value) {
    try {
      Object.defineProperty(obj, key, { get: function () { return value; }, configurable: true });
    } catch (e) {}
  }
  def(navigator, "userAgent", UA);
  def(navigator, "appVersion", UA.replace("Mozilla/", ""));
  def(navigator, "platform", "Win32");
  def(navigator, "vendor", "Google Inc.");
  def(navigator, "maxTouchPoints", 0);
  def(navigator, "oscpu", "Windows NT 10.0; Win64; x64");
  def(navigator, "userAgentData", {
    brands: [
      { brand: "Chromium", version: "131" },
      { brand: "Google Chrome", version: "131" },
      { brand: "Not_A Brand", version: "24" }
    ],
    mobile: false,
    platform: "Windows"
  });
  // 触摸屏笔记本也报 0：有的站点用「能触摸 + 窄屏」判定平板
  try {
    var mm = window.matchMedia;
    window.matchMedia = function (q) {
      if (/pointer:\s*coarse|hover:\s*none/.test(String(q))) {
        return { matches: false, media: q, onchange: null, addListener: function () {}, removeListener: function () {}, addEventListener: function () {}, removeEventListener: function () {}, dispatchEvent: function () { return false; } };
      }
      return mm.apply(window, arguments);
    };
  } catch (e) {}
})();
"#;

pub(crate) const DONE_MARK: &str = "__QINGQIAN_CAPTCHA_DONE__";

pub(crate) const INJECT_BOOT_JS: &str = r##"
(function () {
  if (window.__qqCertBoot) return;
  window.__qqCertBoot = true;

  // ---- 1. 防失焦守卫（仅认证/考试窗口） ----
  //
  // 这层会摘掉页面的 visibilitychange / blur / pagehide 监听器，并每 800ms
  // 遍历一遍全部监听器。普通浏览和视频页不需要它：装上后播放器收不到可见性
  // 事件，页面注册监听器也一直走代理函数，表现为卡顿与播放中断。
  // 浏览器窗口通过 `__qqNoGuard` 跳过，认证/考试窗口保持原行为。
  var origAdd = EventTarget.prototype.addEventListener;
  if (!window.__qqNoGuard) {
  var regs = [];
  var origRemove = EventTarget.prototype.removeEventListener;

  EventTarget.prototype.addEventListener = function (type, fn, opts) {
    try { regs.push({ target: this, type: type, fn: fn, opts: opts }); } catch (e) {}
    return origAdd.call(this, type, fn, opts);
  };
  EventTarget.prototype.removeEventListener = function (type, fn, opts) {
    for (var i = regs.length - 1; i >= 0; i--) {
      var r = regs[i];
      if (r.target === this && r.type === type && r.fn === fn) regs.splice(i, 1);
    }
    return origRemove.call(this, type, fn, opts);
  };

  // 只摘「是否还在前台」这一类。键盘/鼠标/输入框不能碰：
  // 页面自己的作答交互全靠它们，一起摘掉会让表单彻底失灵。
  var WATCH = [
    "visibilitychange", "webkitvisibilitychange",
    "blur", "focus",
    "pagehide", "pageshow",
    "beforeunload", "unload",
    "freeze", "resume"
  ];

  function dropWatch() {
    if (regs.length === 0) return 0;
    var kept = [];
    var dropped = 0;
    for (var i = 0; i < regs.length; i++) {
      var r = regs[i];
      if (WATCH.indexOf(r.type) >= 0) {
        try { origRemove.call(r.target, r.type, r.fn, r.opts); } catch (e) {}
        dropped++;
      } else {
        kept.push(r);
      }
    }
    regs = kept;
    return dropped;
  }

  // 页面用属性赋值写的 document.onvisibilitychange 走不到上面那层，单独清
  function clearProps() {
    try {
      document.onvisibilitychange = null;
      window.onblur = null;
      window.onfocus = null;
      window.onbeforeunload = null;
      window.onpagehide = null;
    } catch (e) {}
  }

  // ---- 2. 进入页面那一瞬间执行一次，之后持续兜底 ----
  function sweep() { clearProps(); dropWatch(); }
  if (document.readyState === "loading") {
    origAdd.call(document, "DOMContentLoaded", sweep, { once: true });
  } else {
    sweep();
  }
  setInterval(sweep, 800);
  }

  // ---- 3. 结构探针 ----
  function skeleton() {
    var L = [];
    L.push("URL    " + location.href);
    L.push("TITLE  " + document.title);

    var fr = document.querySelectorAll("iframe");
    L.push("");
    L.push("IFRAME " + fr.length);
    for (var i = 0; i < fr.length; i++) {
      L.push("  [" + i + "] id=" + (fr[i].id || "-") +
             " class=" + (fr[i].className || "-") +
             " src=" + (fr[i].src || "-").slice(0, 120));
    }

    function count(sel) {
      try { return document.querySelectorAll(sel).length; } catch (e) { return -1; }
    }
    L.push("");
    L.push("FORM   radio=" + count("input[type=radio]") +
           " checkbox=" + count("input[type=checkbox]") +
           " text=" + count("input[type=text]") +
           " textarea=" + count("textarea") +
           " select=" + count("select"));

    L.push("");
    L.push("BODY >");
    var kids = document.body ? document.body.children : [];
    for (var k = 0; k < kids.length && k < 12; k++) {
      L.push("  " + kids[k].tagName.toLowerCase() + "." + (kids[k].className || "").toString().slice(0, 80));
    }

    var map = {};
    var all = document.querySelectorAll("[class]");
    for (var a = 0; a < all.length; a++) {
      var cls = all[a].getAttribute("class") || "";
      var parts = cls.split(/\s+/);
      for (var p = 0; p < parts.length; p++) {
        if (!parts[p]) continue;
        if (!/question|ques|option|answer|stem|topic|timu|xuanxiang|subject|exam|paper|item/i.test(parts[p])) continue;
        map[parts[p]] = (map[parts[p]] || 0) + 1;
      }
    }
    var keys = Object.keys(map).sort(function (x, y) { return map[y] - map[x]; });
    L.push("");
    L.push("CLASS HITS " + keys.length);
    for (var q = 0; q < keys.length && q < 40; q++) {
      L.push("  " + map[keys[q]] + "x  " + keys[q]);
    }
    return L.join("\n");
  }

  function panel() {
    if (document.getElementById("__qqPanel")) return;
    var box = document.createElement("div");
    box.id = "__qqPanel";
    box.style.cssText = "position:fixed;left:0;top:0;right:0;bottom:0;z-index:2147483647;background:rgba(8,14,11,.96);color:#d8ffe9;font:12px/1.6 Consolas,monospace;padding:16px;overflow:auto;white-space:pre-wrap;display:none";
    var bar = document.createElement("div");
    bar.style.cssText = "margin-bottom:10px;display:flex;gap:8px";
    var copy = document.createElement("button");
    copy.textContent = "复制全文";
    copy.style.cssText = "padding:6px 14px;border:0;border-radius:8px;background:#3ddc97;color:#08130d;font-weight:700";
    var close = document.createElement("button");
    close.textContent = "关闭";
    close.style.cssText = "padding:6px 14px;border:0;border-radius:8px;background:#22352c;color:#d8ffe9";
    var text = document.createElement("textarea");
    text.style.cssText = "width:100%;height:calc(100% - 46px);background:transparent;border:0;color:#d8ffe9;font:12px/1.6 Consolas,monospace;resize:none;outline:none";
    text.value = skeleton();
    copy.onclick = function () {
      text.select();
      try { document.execCommand("copy"); } catch (e) {}
      copy.textContent = "已复制";
    };
    close.onclick = function () { box.style.display = "none"; };
    bar.appendChild(copy);
    bar.appendChild(close);
    box.appendChild(bar);
    box.appendChild(text);
    document.body.appendChild(box);
    box.style.display = "block";
  }

  // ---- 4. 隐蔽浮层：一个点、几条弹幕、一圈呼吸灯 ----
  //
  // 设计目标只有一条：别被看见。
  //   · 点   —— 9px，颜色贴着页面留白的灰度，能拖到任意位置，位置记在 localStorage
  //   · 弹幕 —— 只在出结果时从右边飘过几条，几秒后自己消失，不占任何版面
  //   · 呼吸灯 —— 接管作答期间窗口四边微亮，用「边缘的光」代替面板
  //
  // 三层都不吃点击：容器 pointer-events:none，只有那个点可点，
  // 而且点只有 9px，压不到页面上任何一排按钮。
  var HOT_KEY = "qqHotPos";
  var COLOR = { ok: "#17694A", warn: "#8E6413", dim: "#7A8B82", done: "#14352A" };
  var LANES = [0.12, 0.20, 0.29, 0.38, 0.58, 0.70];
  var laneFree = [0, 0, 0, 0, 0, 0];
  var dmRoot = null;
  var glowEl = null;
  var glowTimer = null;
  var glowBright = false;
  var beatTimer = null;

  function ensureLayer() {
    if (!document.body) return false;
    if (!dmRoot) {
      dmRoot = document.createElement("div");
      dmRoot.id = "__qqDm";
      dmRoot.style.cssText = "position:fixed;left:0;top:0;right:0;bottom:0;z-index:2147483641;pointer-events:none;overflow:hidden;contain:strict";
      document.body.appendChild(dmRoot);
    }
    if (!glowEl) {
      glowEl = document.createElement("div");
      glowEl.id = "__qqGlow";
      glowEl.style.cssText = "position:fixed;left:0;top:0;right:0;bottom:0;z-index:2147483640;pointer-events:none;opacity:0;transition:opacity 1.4s ease-in-out;box-shadow:inset 0 0 0 1.5px rgba(61,220,151,.40),inset 0 0 38px 2px rgba(61,220,151,.22),inset 0 0 150px 14px rgba(61,220,151,.12)";
      document.body.appendChild(glowEl);
    }
    return true;
  }

  // 弹幕：用 rAF 手动跑，不写 @keyframes —— 站点 CSP 常常连 style 标签都拦，
  // 但拦不住元素上的行内 style 与脚本里的 transform。
  function say(text, tone) {
    if (!text || !ensureLayer()) return;
    var el = document.createElement("i");
    el.textContent = String(text);
    el.style.cssText = "position:absolute;left:0;top:0;width:max-content;max-width:86vw;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;font:500 12.5px/1.5 'PingFang SC','Microsoft YaHei',system-ui,sans-serif;letter-spacing:.02em;color:" + (COLOR[tone] || COLOR.dim) + ";text-shadow:0 0 6px rgba(255,255,255,.96),0 0 2px rgba(255,255,255,.9);transform:translate3d(100vw,0,0);opacity:0;will-change:transform,opacity";
    dmRoot.appendChild(el);
    var wide = el.offsetWidth || 240;

    // 挑一条最久没用的轨道，避免几条弹幕叠成一坨
    var lane = 0;
    for (var i = 1; i < LANES.length; i++) if (laneFree[i] < laneFree[lane]) lane = i;
    laneFree[lane] = performance.now();
    // 弹幕也走可视区：按布局视口算的话，安卓上会有半条飘在可视区外面
    var vb = viewBox();
    var y = Math.round(vb.top + vb.h * LANES[lane]);
    var dur = 5200 * (0.9 + Math.random() * 0.25);
    var t0 = performance.now();

    function step(now) {
      var k = (now - t0) / dur;
      if (k >= 1 || !el.parentNode) {
        if (el.parentNode) el.parentNode.removeChild(el);
        return;
      }
      var x = vb.left + vb.w - k * (vb.w + wide + 60);
      var fade = k < 0.08 ? k / 0.08 : (k > 0.84 ? (1 - k) / 0.16 : 1);
      el.style.transform = "translate3d(" + x.toFixed(1) + "px," + y + "px,0)";
      el.style.opacity = (fade * 0.66).toFixed(3);
      requestAnimationFrame(step);
    }
    requestAnimationFrame(step);
  }

  // 关灯回调（mount 里注册：停脉动、清掉兜底超时）
  var glowOff = [];

  // 呼吸灯：亮着时 opacity 在 0.24 ↔ 0.78 之间来回，1.6s 一次
  //
  // `window.__qqGlowOn` 是这一层的**权威状态**：页内点击（禁止二次发送）、
  // 宿主轮询（对账：灯亮着但宿主没在答 → 强制关）都读它。
  // 灯灭不走 1.4s 的缓入缓出——用户看到的是「接管结束还亮着」，
  // 所以关灯改成快速的 0.28s 衰减。
  function glow(on) {
    if (!ensureLayer()) return;
    on = !!on;
    window.__qqGlowOn = on;
    if (on) {
      glowEl.style.transition = "opacity 1.4s ease-in-out";
      // 心跳看门狗：宿主每 800ms 用 MARK_PROBE_JS 打一次 `__qqBeat`。
      // 心跳断了（宿主退出、窗口被回收、脚本被换掉）就说明「AI 已经不在干活了」，
      // 灯必须自己灭——否则页面侧那道 180 秒兜底会让光幕亮三分钟，
      // 看起来像 AI 还在答题。
      if (!beatTimer) {
        beatTimer = setInterval(function () {
          var beat = window.__qqBeat || 0;
          if (!beat || Date.now() - beat > 12000) {
            say("宿主没响应，灯已关掉", "warn");
            glow(false);
          }
        }, 2000);
      }
      if (glowTimer) return;
      glowBright = true;
      glowEl.style.opacity = "0.78";
      glowTimer = setInterval(function () {
        glowBright = !glowBright;
        glowEl.style.opacity = glowBright ? "0.78" : "0.24";
      }, 1600);
    } else {
      if (glowTimer) { clearInterval(glowTimer); glowTimer = null; }
      if (beatTimer) { clearInterval(beatTimer); beatTimer = null; }
      glowEl.style.transition = "opacity .28s ease-out";
      glowEl.style.opacity = "0";
      // 关灯 = 这一轮作答结束，顺手把页面侧的收尾（stop 脉动、清超时）跑掉
      for (var i = 0; i < glowOff.length; i++) {
        try { glowOff[i](); } catch (e) {}
      }
    }
  }

  // 给宿主脚本桥用的两个入口（Rust 侧 page_say / page_glow 调它们）
  window.__qqSay = say;
  window.__qqGlow = glow;

  function loadPos() {
    try {
      var raw = localStorage.getItem(HOT_KEY);
      if (!raw) return null;
      var p = JSON.parse(raw);
      if (typeof p.x !== "number" || typeof p.y !== "number") return null;
      return p;
    } catch (e) { return null; }
  }

  // 可视区盒子：position:fixed 的元素要摆进「用户真正看得见的那块」，
  // 而不是按 innerWidth/innerHeight 摆。
  //
  // 安卓内置浏览器开着 useWideViewPort + loadWithOverviewMode，布局视口
  // （innerWidth/innerHeight）经常比可视区大一圈：照布局视口把点摆到右边
  // 或下边，点就被摆到了可视区外面——用户看到的是「答题按钮不见了」。
  // visualViewport 描述的才是缩放/软键盘/旋屏之后真实可见的那块。
  //
  // 返回的是「布局视口坐标系」下的可摆区域（fixed 元素用的就是这套坐标）：
  // 取可视区与布局视口的交集，两边都不越界。
  function viewBox() {
    var W = window.innerWidth || 0;
    var H = window.innerHeight || 0;
    var box = { left: 0, top: 0, w: W, h: H };
    var vv = window.visualViewport;
    if (vv) {
      var l = vv.offsetLeft || 0;
      var t = vv.offsetTop || 0;
      var w = vv.width || 0;
      var h = vv.height || 0;
      // 早期实现会报 0，或者比布局视口还大（缩放 <1）；两种情况都退回布局视口
      if (w > 0 && h > 0) {
        var right = Math.min(W || l + w, l + w);
        var bottom = Math.min(H || t + h, t + h);
        box.left = Math.max(0, Math.min(l, right - 15));
        box.top = Math.max(0, Math.min(t, bottom - 15));
        box.w = Math.max(15, right - box.left);
        box.h = Math.max(15, bottom - box.top);
        return box;
      }
    }
    // 没有 visualViewport 就退到 documentElement.clientWidth/Height：
    // 它至少不含滚动条，比 innerWidth/innerHeight 更接近可见区
    var de = document.documentElement;
    if (de && de.clientWidth > 0) {
      box.w = Math.min(box.w || de.clientWidth, de.clientWidth);
      box.h = Math.min(box.h || de.clientHeight, de.clientHeight);
    }
    return box;
  }

  function clampPos(x, y) {
    var b = viewBox();
    var max = { x: Math.max(b.left, b.left + b.w - 14), y: Math.max(b.top, b.top + b.h - 14) };
    return {
      x: Math.min(Math.max(b.left, x), max.x),
      y: Math.min(Math.max(b.top, y), max.y)
    };
  }

  function mount() {
    // 启动脚本会被 WebView2 注入到每个 iframe；浮层只该出现在顶层文档里，
    // 否则一个页面里十几个 iframe 会各长一套
    if (window.top !== window) return;
    if (document.getElementById("__qqHot")) return;
    if (!ensureLayer()) return;

    // 默认位置贴着「可视区右上」，跟布局视口大小无关。
    // 存过的位置也夹一遍：换设备/换缩放之后旧坐标可能已经在可视区外面。
    var box0 = viewBox();
    var pos = loadPos() || { x: Math.round(box0.left + box0.w - 22), y: Math.round(box0.top + box0.h * 0.5) };
    pos = clampPos(pos.x, pos.y);

    var hot = document.createElement("div");
    hot.id = "__qqHot";
    hot.style.cssText = "position:fixed;left:" + pos.x + "px;top:" + pos.y + "px;width:15px;height:15px;display:flex;align-items:center;justify-content:center;z-index:2147483643;cursor:grab;touch-action:none;background:transparent";
    hot.title = "";
    var dot = document.createElement("div");
    dot.style.cssText = "width:9px;height:9px;border-radius:50%;background:rgba(24,44,34,.16);transition:background .18s ease,box-shadow .18s ease";
    hot.appendChild(dot);
    document.body.appendChild(hot);

    function paint(active) {
      dot.style.background = active ? "rgba(61,220,151,.72)" : "rgba(24,44,34,.16)";
      dot.style.boxShadow = active ? "0 0 0 5px rgba(61,220,151,.14)" : "none";
    }
    hot.addEventListener("pointerenter", function () { paint(true); }, true);
    hot.addEventListener("pointerleave", function () { paint(false); }, true);

    // 作答期间点自己呼吸：不用文字，也不用弹窗
    var pulse = null;
    function busy(on) {
      if (on) {
        if (pulse) return;
        var lit = false;
        pulse = setInterval(function () {
          lit = !lit;
          paint(lit);
        }, 900);
      } else {
        if (pulse) { clearInterval(pulse); pulse = null; }
        paint(false);
      }
    }

    var sx = 0, sy = 0, ox = 0, oy = 0, moved = false, dragging = false;
    var pressTimer = null, longFired = false;
    var clickAt = 0, clickTimer = null;

    function setPos(x, y) {
      var p = clampPos(x, y);
      hot.style.left = p.x + "px";
      hot.style.top = p.y + "px";
    }

    // 触发一次作答：握手的还是原来那个 window.__qqFillReq，
    // 宿主轮询到了就落锁、开呼吸灯、逐题填
    //
    // 接管正在进行时点这个点**什么都不许发**：以前这里只看 `__qqFillReq` 标记，
    // 而宿主接单后第一件事就是把这个标记清掉——于是答题中途再点一下，
    // 标记又被置回 true，宿主 busy 里 continue 掉但标记留着，
    // 这一轮结束后立刻被读成「第二次请求」，灯和脉动又亮一遍。
    function requestFill() {
      if (window.__qqGlowOn === true) {
        say("正在答题，这一轮结束再点", "warn");
        return;
      }
      if (window.__qqFillReq === true) return;
      window.__qqFillReq = true;
      glow(true);
      busy(true);
      say("收到，开始答题", "dim");
      // 宿主没接上（脚本桥被拆、窗口正在关）不能让它永远亮着
      setTimeout(function () {
        if (window.__qqFillReq === true) {
          glow(false);
          say("宿主没响应，点一下再试", "warn");
        }
      }, 90000);
      // 收尾不靠定时器：灯由宿主在答完后关掉（page_glow(false)），
      // 宿主若整个没了，则由 glow 里的心跳看门狗在两拍之内熄灯。
    }

    function toggleSize() {
      // 桌面答题页挤在 480px 里会断行，手机版答题页放到 1280px 会散架，
      // 窗口尺寸交给宿主改，页面自己的响应式会跟着重排
      var wide = window.__qqSize !== "narrow";
      window.__qqSize = wide ? "narrow" : "wide";
      say(wide ? "切到窄屏" : "切到宽屏", "dim");
    }

    // Alt+G：和点一下这颗小点等价。
    // 小点被页面浮层压住、或者已经拖到边缘看不清时，这是唯一的触发入口。
    // 用 e.code 而不是 e.key：Alt 组合键下 key 会随键盘布局变成别的字符。
    window.addEventListener("keydown", function (e) {
      if (!e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
      if (e.code !== "KeyG") return;
      e.preventDefault();
      e.stopPropagation();
      requestFill();
    }, true);

    hot.addEventListener("pointerdown", function (e) {
      e.preventDefault();
      try { hot.setPointerCapture(e.pointerId); } catch (err) {}
      sx = e.clientX; sy = e.clientY;
      ox = parseFloat(hot.style.left) || 0;
      oy = parseFloat(hot.style.top) || 0;
      moved = false; dragging = true; longFired = false;
      hot.style.cursor = "grabbing";
      paint(true);
      // 长按 = 结构面板（老的「青签 · 结构」按钮，只留给排障）
      pressTimer = setTimeout(function () {
        if (!moved) { longFired = true; dragging = false; panel(); }
      }, 800);
    }, true);

    hot.addEventListener("pointermove", function (e) {
      if (!dragging) return;
      var dx = e.clientX - sx;
      var dy = e.clientY - sy;
      if (!moved && (Math.abs(dx) > 4 || Math.abs(dy) > 4)) {
        moved = true;
        clearTimeout(pressTimer);
      }
      if (moved) setPos(ox + dx, oy + dy);
    }, true);

    hot.addEventListener("pointerup", function (e) {
      if (!dragging && !moved) return;
      dragging = false;
      clearTimeout(pressTimer);
      hot.style.cursor = "grab";
      try { hot.releasePointerCapture(e.pointerId); } catch (err) {}
      if (moved) {
        var p = clampPos(parseFloat(hot.style.left) || 0, parseFloat(hot.style.top) || 0);
        try { localStorage.setItem(HOT_KEY, JSON.stringify(p)); } catch (err) {}
        paint(false);
        return;
      }
      if (longFired) { paint(false); return; }
      // 修饰键留给排障：Shift = 导出 DOM，Alt = 通用探针
      if (e.shiftKey) {
        window.__qqDumpReq = true;
        say("正在导出页面结构", "dim");
        paint(false);
        return;
      }
      if (e.altKey) {
        window.__qqProbeReq = true;
        say("正在跑通用探针", "dim");
        paint(false);
        return;
      }
      // 单击 / 双击要分得开：单击延后 340ms 再触发，双击改成切宽窄屏
      var now = Date.now();
      if (now - clickAt < 340) {
        clearTimeout(clickTimer);
        clickAt = 0;
        toggleSize();
        paint(false);
        return;
      }
      clickAt = now;
      clickTimer = setTimeout(function () {
        clickAt = 0;
        requestFill();
      }, 340);
      paint(false);
    }, true);

    // 拖到可视区外再转回来时把点拉回可见区。
    // 安卓上要盯的不只是 resize：旋屏改了可视区、捏合缩放改了可视范围、
    // 弹出软键盘又把可视区顶小——这几种都要重新夹一次，否则点又跑到外面去了。
    function keepVisible() {
      setPos(parseFloat(hot.style.left) || 0, parseFloat(hot.style.top) || 0);
    }
    window.addEventListener("resize", keepVisible);
    window.addEventListener("orientationchange", function () {
      setTimeout(keepVisible, 220);
    });
    if (window.visualViewport) {
      window.visualViewport.addEventListener("resize", keepVisible);
      window.visualViewport.addEventListener("scroll", keepVisible);
    }

    // 宿主答完会把灯关掉；关灯时顺手停掉那颗小绿灯的脉动
    glowOff.push(function () {
      busy(false);
    });
    window.addEventListener("pagehide", function () { busy(false); });
  }
  if (document.readyState === "loading") {
    origAdd.call(document, "DOMContentLoaded", mount, { once: true });
  } else {
    mount();
  }
})();
"##;

pub(crate) const BROWSER_BAR_JS: &str = r#"
(function () {
  if (window.__qqBarBoot) return;
  window.__qqBarBoot = true;
  // 启动脚本会注入到每个 iframe，地址栏只属于顶层文档
  if (window.top !== window) return;

  var POS_KEY = "__qqBarPos";
  var COLLAPSE_KEY = "__qqBarCollapsed";

  function loadPos() {
    try {
      var raw = localStorage.getItem(POS_KEY);
      if (!raw) return null;
      var p = JSON.parse(raw);
      if (p && typeof p.x === "number" && typeof p.y === "number") return p;
    } catch (e) {}
    return null;
  }
  function savePos(p) {
    try { localStorage.setItem(POS_KEY, JSON.stringify(p)); } catch (e) {}
  }
  function loadCollapsed() {
    try { return localStorage.getItem(COLLAPSE_KEY) !== "0"; } catch (e) { return true; }
  }
  function saveCollapsed(v) {
    try { localStorage.setItem(COLLAPSE_KEY, v ? "1" : "0"); } catch (e) {}
  }

  // 可视区盒子（布局视口坐标）：地址栏也要摆进用户看得见的那块。
  // 安卓内置浏览器开着 useWideViewPort/loadWithOverviewMode，布局视口常常
  // 比可视区大；照 innerWidth/innerHeight 摆在右下角，就会摆到可视区外面。
  function viewBox() {
    var W = window.innerWidth || 0;
    var H = window.innerHeight || 0;
    var box = { left: 0, top: 0, w: W, h: H };
    var vv = window.visualViewport;
    if (vv) {
      var l = vv.offsetLeft || 0;
      var t = vv.offsetTop || 0;
      var w = vv.width || 0;
      var h = vv.height || 0;
      if (w > 0 && h > 0) {
        var right = Math.min(W || l + w, l + w);
        var bottom = Math.min(H || t + h, t + h);
        box.left = Math.max(0, Math.min(l, right - 30));
        box.top = Math.max(0, Math.min(t, bottom - 30));
        box.w = Math.max(30, right - box.left);
        box.h = Math.max(30, bottom - box.top);
        return box;
      }
    }
    var de = document.documentElement;
    if (de && de.clientWidth > 0) {
      box.w = Math.min(box.w || de.clientWidth, de.clientWidth);
      box.h = Math.min(box.h || de.clientHeight, de.clientHeight);
    }
    return box;
  }

  // 与 Rust 侧 normalize_target 同一套规则：空 → 必应首页，带协议原样，
  // 无空格且含点 → 补 https，其余当搜索词
  function normalize(raw) {
    var text = String(raw || "").trim();
    if (!text) return "https://www.bing.com/";
    if (/^https?:\/\//i.test(text)) return text;
    if (!/\s/.test(text) && text.indexOf(".") >= 0) return "https://" + text;
    return "https://www.bing.com/search?q=" + encodeURIComponent(text);
  }

  function makeBtn(text, title) {
    var b = document.createElement("button");
    b.type = "button";
    b.textContent = text;
    b.title = title;
    b.style.cssText = "height:24px;min-width:24px;padding:0 6px;border:1px solid rgba(61,220,151,.28);border-radius:6px;background:#12201a;color:#8ff0c2;font-size:12px;line-height:1;cursor:pointer;flex:none";
    return b;
  }

  function makeGrip() {
    var g = document.createElement("div");
    g.title = "按住拖动";
    g.textContent = "⋮⋮";
    g.style.cssText = "width:14px;height:24px;display:flex;align-items:center;justify-content:center;color:#4c7a63;font-size:10px;line-height:1;cursor:grab;user-select:none;touch-action:none;flex:none";
    return g;
  }

  function mount() {
    if (!document.body) {
      requestAnimationFrame(mount);
      return;
    }
    if (document.getElementById("__qqDock")) return;

    var dock = document.createElement("div");
    dock.id = "__qqDock";
    dock.style.cssText = "position:fixed;left:0;top:0;z-index:2147483647;display:flex;align-items:center;font:12px/1.4 system-ui,-apple-system,sans-serif;color:#d8ffe9";

    // ---- 收起态：一颗小胶囊，返回 / 刷新 / 展开 / 关闭 ----
    var pill = document.createElement("div");
    pill.id = "__qqPill";
    pill.style.cssText = "display:flex;align-items:center;gap:2px;padding:3px 4px 3px 2px;box-sizing:border-box;border:1px solid rgba(61,220,151,.3);border-radius:999px;background:rgba(8,14,11,.94);box-shadow:0 6px 18px -8px rgba(0,0,0,.9)";

    var pillGrip = makeGrip();
    var pillBack = makeBtn("←", "后退");
    var pillReload = makeBtn("⟳", "刷新");
    var pillExpand = makeBtn("☰", "展开地址栏");
    var pillClose = makeBtn("×", "关闭网页");
    pill.appendChild(pillGrip);
    pill.appendChild(pillBack);
    pill.appendChild(pillReload);
    pill.appendChild(pillExpand);
    pill.appendChild(pillClose);

    // ---- 展开态：浮动面板，不占满整行，可拖到任意位置 ----
    var panel = document.createElement("div");
    panel.id = "__qqPanel";
    panel.style.cssText = "display:none;align-items:center;gap:4px;padding:4px;box-sizing:border-box;border:1px solid rgba(61,220,151,.3);border-radius:10px;background:rgba(8,14,11,.96);box-shadow:0 10px 26px -12px rgba(0,0,0,.95)";

    var panelGrip = makeGrip();
    var pBack = makeBtn("←", "后退");
    var pForward = makeBtn("→", "前进");
    var pReload = makeBtn("⟳", "刷新");

    var input = document.createElement("input");
    input.type = "text";
    input.placeholder = "输入网址或搜索词，回车打开";
    input.style.cssText = "width:min(44vw,300px);min-width:110px;height:26px;padding:0 8px;box-sizing:border-box;border:1px solid rgba(61,220,151,.25);border-radius:6px;background:#0e1512;color:#d8ffe9;font-size:12px;outline:none";
    if (location.href !== "about:blank") input.value = location.href;

    var pCollapse = makeBtn("⌃", "收起地址栏");
    var pClose = makeBtn("×", "关闭网页");

    panel.appendChild(panelGrip);
    panel.appendChild(pBack);
    panel.appendChild(pForward);
    panel.appendChild(pReload);
    panel.appendChild(input);
    panel.appendChild(pCollapse);
    panel.appendChild(pClose);

    dock.appendChild(pill);
    dock.appendChild(panel);
    document.body.appendChild(dock);

    // ---- 动作 ----
    // 本地动作直接执行：不经过宿主轮询，点完立即生效
    function act(name) {
      if (name === "back") { history.back(); return; }
      if (name === "forward") { history.forward(); return; }
      if (name === "reload") { location.reload(); return; }
      if (name === "close") {
        // window.close 只对脚本打开的窗口有效，真正关窗交给宿主
        window.__qqCmd = "close";
        try { window.close(); } catch (e) {}
      }
    }

    function go(value) {
      var url = normalize(value);
      input.blur();
      // 直接由页面导航：回车即开始加载，不再等宿主每 800ms 取一次命令
      location.href = url;
    }

    pillBack.onclick = function () { act("back"); };
    pillReload.onclick = function () { act("reload"); };
    pillClose.onclick = function () { act("close"); };
    pillExpand.onclick = function () { show(false); input.focus(); };

    pBack.onclick = function () { act("back"); };
    pForward.onclick = function () { act("forward"); };
    pReload.onclick = function () { act("reload"); };
    pClose.onclick = function () { act("close"); };
    pCollapse.onclick = function () { show(true); };

    input.addEventListener("focus", function () { input.select(); });
    // 捕获阶段拦回车：页面的全局快捷键（搜索框、提交表单）不能抢走地址栏输入
    input.addEventListener("keydown", function (e) {
      if (e.key !== "Enter") return;
      var value = input.value.trim();
      if (!value) return;
      e.preventDefault();
      e.stopPropagation();
      go(value);
    }, true);

    // ---- 位置与形态 ----
    var pos = loadPos();

    function active() {
      return pill.style.display === "none" ? panel : pill;
    }

    function place() {
      var el = active();
      var w = el.offsetWidth || 140;
      var h = el.offsetHeight || 30;
      var b = viewBox();
      // pos 只存「用户拖到的位置」。两种形态宽度差很多，展开时临时夹进可视区，
      // 但不要写回 pos——否则每展开一次，胶囊的位置就被推着漂移一格
      var base = pos || {
        x: b.left + b.w - w - 12,
        y: b.top + b.h - h - 16
      };
      var x = Math.min(Math.max(b.left, base.x), Math.max(b.left, b.left + b.w - w));
      var y = Math.min(Math.max(b.top, base.y), Math.max(b.top, b.top + b.h - h));
      dock.style.left = x + "px";
      dock.style.top = y + "px";
    }

    function show(collapsed) {
      pill.style.display = collapsed ? "flex" : "none";
      panel.style.display = collapsed ? "none" : "flex";
      saveCollapsed(collapsed);
      // 两种形态宽高差很多，换完要重新夹一次，否则展开后可能有一半在屏幕外
      requestAnimationFrame(place);
    }

    function bindDrag(handle) {
      var drag = null;
      handle.addEventListener("pointerdown", function (e) {
        if (e.button !== 0) return;
        var rect = dock.getBoundingClientRect();
        drag = {
          dx: e.clientX - rect.left,
          dy: e.clientY - rect.top,
          sx: e.clientX,
          sy: e.clientY,
          moved: false
        };
        try { handle.setPointerCapture(e.pointerId); } catch (err) {}
        e.preventDefault();
        handle.style.cursor = "grabbing";
      });
      handle.addEventListener("pointermove", function (e) {
        if (!drag) return;
        var dx = e.clientX - drag.sx;
        var dy = e.clientY - drag.sy;
        if (!drag.moved) {
          if (Math.abs(dx) < 3 && Math.abs(dy) < 3) return;
          drag.moved = true;
        }
        var el = active();
        var w = el.offsetWidth;
        var h = el.offsetHeight;
        var b = viewBox();
        var x = e.clientX - drag.dx;
        var y = e.clientY - drag.dy;
        x = Math.min(Math.max(b.left, x), Math.max(b.left, b.left + b.w - w));
        y = Math.min(Math.max(b.top, y), Math.max(b.top, b.top + b.h - h));
        dock.style.left = x + "px";
        dock.style.top = y + "px";
        pos = { x: x, y: y };
      });
      handle.addEventListener("pointerup", function (e) {
        if (!drag) return;
        var moved = drag.moved;
        drag = null;
        handle.style.cursor = "grab";
        try { handle.releasePointerCapture(e.pointerId); } catch (err) {}
        if (moved) savePos(pos);
      });
      handle.addEventListener("pointercancel", function () {
        drag = null;
        handle.style.cursor = "grab";
      });
    }

    bindDrag(pillGrip);
    bindDrag(panelGrip);

    window.addEventListener("resize", function () { place(); });
    // 安卓：旋屏、捏合缩放、软键盘都会改可视区，地址栏要跟着重新夹一次
    window.addEventListener("orientationchange", function () { setTimeout(place, 220); });
    if (window.visualViewport) {
      window.visualViewport.addEventListener("resize", function () { place(); });
      window.visualViewport.addEventListener("scroll", function () { place(); });
    }

    // 页面自己跳转后地址栏要跟上；输入框有焦点时不打断用户
    setInterval(function () {
      if (!document.getElementById("__qqDock")) {
        if (document.body) document.body.appendChild(dock);
        return;
      }
      if (document.activeElement === input) return;
      if (location.href === "about:blank") return;
      if (input.value !== location.href) input.value = location.href;
    }, 1000);

    show(loadCollapsed());
  }

  // 不等 DOMContentLoaded：body 一出现就挂，页面开始渲染就能看到胶囊
  mount();
})();
"#;

/// 内置浏览器的 geolocation 覆盖脚本。
///
/// Windows 没有系统级位置注入接口，模拟坐标只能作用于青签自己开的 WebView：
/// 在页面脚本执行前把 `navigator.geolocation` 换成返回模拟坐标的实现。
///
/// 这层最怕的不是「坐标假」，而是「假得太干净」+「留下可枚举的指纹」。站点的
/// 检测成本从低到高依次是：翻 `window` 上的怪全局、比 `Function.prototype.toString`
/// 是不是 `[native code]`、查 `instanceof Geolocation` 和原型链、量回调延迟是不是 0ms、
/// 看 `accuracy` 是不是恒定值、比对 `permissions.query` 的状态是否自洽。所以这里：
///
/// 1. 不再往 `window` 写任何东西，也不往原型上挂东西——坐标更新走一条名字随机
///    （`__QQ_CHAN__`）的 CustomEvent：页面上既没有可枚举的全局，也没有原型属性，
///    listener 本身从页面 JS 里也枚举不到。站点无法写死 "if (window.xxx)" 的规则；
/// 2. 包装函数统一伪装成原生实现（`toString` 输出 `[native code]`）；
/// 3. 返回的对象撑起真实原型链（`instanceof Geolocation/GeolocationPosition/
///    GeolocationCoordinates` 全为真），字段是只读访问器，`toJSON` 走原生实现；
/// 4. 回调一律异步（120~600ms 的冷启动延迟），`watchPosition` 首帧也不许同步；
/// 5. 精度落在 5~15 米（与安卓注入档位一致），每帧 ±8% 抖动，不再有「桌面 PC 报
///    20 米」这种物理上给不出来的值；
/// 6. 每次读数做布朗微漂移并向锚点轻微回归：真实定位在抖，但不会瞬移；
/// 7. `timestamp` 取定位 fix 的时刻（比当前时间早几十~几百毫秒），不是 `Date.now()`。
///
/// `__QQ_GEO__` 在建窗口时替换为 `null` 或 `{ lat, lng }` 快照，`__QQ_CHAN__` 换成
/// 本进程的随机通道名。
pub(crate) const MOCK_GEO_SCRIPT: &str = r##"
(function () {
  // 没有幂等哨兵：这段只在 WebView 的 initialization_script 里跑，每个文档一次。
  // 只要不把安装逻辑拿去 eval，就不会重复安装；而重复安装才需要哨兵，哨兵本身
  // （`window.__qqGeo` 或原型上的属性）反而是最便宜的一行指纹。
  if (typeof Geolocation === "undefined" ||
      typeof GeolocationPosition === "undefined" ||
      typeof GeolocationCoordinates === "undefined") return;

  var real = navigator.geolocation;
  if (!real) return;

  // ---- 1. 让自家函数看起来是原生 ----
  var fakes = new WeakSet();
  var origToString = Function.prototype.toString;
  var patchedToString = function () {
    if (fakes.has(this)) return "function " + (this.name || "") + "() { [native code] }";
    return origToString.call(this);
  };
  try { Object.defineProperty(patchedToString, "name", { value: "toString" }); } catch (e) {}
  fakes.add(patchedToString);
  try {
    Object.defineProperty(Function.prototype, "toString", {
      value: patchedToString, writable: true, configurable: true, enumerable: false
    });
  } catch (e) {}
  function asNative(fn, name) {
    if (name) { try { Object.defineProperty(fn, "name", { value: name }); } catch (e) {} }
    fakes.add(fn);
    return fn;
  }

  // ---- 2. 定位状态 ----
  // __QQ_GEO__ 在建窗口时替换为 null 或 { lat, lng }
  var anchor = __QQ_GEO__;
  var cur = anchor ? { lat: anchor.lat, lng: anchor.lng } : null;
  var base = 8;      // 基准精度（米）
  var acc = 8;       // 当前帧精度
  var lastAt = 0;    // 上一次出点的时刻
  var seq = 0;
  var timers = {};

  function rand() { return Math.random(); }

  function reseed() {
    if (!cur) return;
    // 5~15 米：和安卓注入档位保持一致
    base = 5 + rand() * 10;
    acc = base;
    lastAt = 0;
    anchor = { lat: cur.lat, lng: cur.lng };
  }
  reseed();

  function offsetMeters(m, lat) {
    return {
      dy: m / 111320,
      dx: m / (111320 * Math.max(0.2, Math.cos(lat * Math.PI / 180)))
    };
  }

  // 布朗微漂移 + 向锚点回归：漂得动，但不会漂到隔壁楼
  function drift() {
    if (!cur) return;
    var now = Date.now();
    var dt = lastAt ? Math.min(60, (now - lastAt) / 1000) : 0;
    lastAt = now;
    var want = base * (0.05 + rand() * 0.10) + (rand() < 0.15 ? base * 0.25 : 0);
    var cap = 8 * Math.max(dt, 0.2);          // 上限 8 m/s
    var step = Math.min(want, cap);
    var ang = rand() * Math.PI * 2;
    var d = offsetMeters(step, cur.lat);
    cur.lat += d.dy * Math.sin(ang) + (anchor.lat - cur.lat) * 0.03;
    cur.lng += d.dx * Math.cos(ang) + (anchor.lng - cur.lng) * 0.03;
    acc = Math.max(4, Math.min(22, base * (0.92 + rand() * 0.16)));
  }

  function makeCoords() {
    var c = Object.create(GeolocationCoordinates.prototype);
    function fixed(name, value) {
      Object.defineProperty(c, name, {
        get: asNative(function () { return value; }, "get " + name),
        enumerable: true, configurable: true
      });
    }
    fixed("latitude", cur.lat);
    fixed("longitude", cur.lng);
    Object.defineProperty(c, "accuracy", {
      get: asNative(function () { return acc; }, "get accuracy"),
      enumerable: true, configurable: true
    });
    // 桌面 WebView 没有气压计/GPS，altitude/heading/speed 就是 null
    fixed("altitude", null);
    fixed("altitudeAccuracy", null);
    fixed("heading", null);
    fixed("speed", null);
    return c;
  }

  function makePosition() {
    // 定位 fix 的耗时落在时间戳上：真实 timestamp 总要早于回调时刻
    var ts = Date.now() - (40 + rand() * 260);
    var coords = makeCoords();
    var p = Object.create(GeolocationPosition.prototype);
    Object.defineProperty(p, "coords", {
      get: asNative(function () { return coords; }, "get coords"),
      enumerable: true, configurable: true
    });
    Object.defineProperty(p, "timestamp", {
      get: asNative(function () { return ts; }, "get timestamp"),
      enumerable: true, configurable: true
    });
    return p;
  }

  function geoError(code, message) {
    if (typeof GeolocationPositionError === "undefined") return { code: code, message: message };
    var e = Object.create(GeolocationPositionError.prototype);
    Object.defineProperty(e, "code", {
      get: asNative(function () { return code; }, "get code"),
      enumerable: true, configurable: true
    });
    Object.defineProperty(e, "message", {
      get: asNative(function () { return message; }, "get message"),
      enumerable: true, configurable: true
    });
    return e;
  }

  function waitFor(opts) {
    var o = (opts && typeof opts === "object") ? opts : {};
    // maximumAge 命中缓存：很快回，但依然异步
    if (typeof o.maximumAge === "number" && o.maximumAge > 0 &&
        lastAt && (Date.now() - lastAt) <= o.maximumAge) {
      return 5 + rand() * 25;
    }
    return 120 + rand() * 480;
  }

  var getCurrentPosition = asNative(function getCurrentPosition(ok, err, opts) {
    var wait = waitFor(opts);
    var timeout = (opts && typeof opts === "object" && typeof opts.timeout === "number")
      ? opts.timeout : 0;
    if (timeout > 0 && wait > timeout) {
      if (typeof err === "function") {
        setTimeout(function () { err(geoError(3, "Timeout expired")); }, timeout);
      }
      return;
    }
    setTimeout(function () {
      drift();
      if (cur && typeof ok === "function") ok(makePosition());
    }, wait);
  }, "getCurrentPosition");

  var clearWatch = asNative(function clearWatch(id) {
    if (timers[id]) {
      clearTimeout(timers[id]);
      delete timers[id];
    }
  }, "clearWatch");

  function schedule(id, ok) {
    // 1Hz ±30%：真机静止时 GNSS 就在这个量级，间隔还带抖动
    var tick = 1000 * (0.7 + rand() * 0.6);
    timers[id] = setTimeout(function () {
      if (!timers[id]) return;
      drift();
      if (cur && typeof ok === "function") ok(makePosition());
      schedule(id, ok);
    }, tick);
  }

  var watchPosition = asNative(function watchPosition(ok, err, opts) {
    var id = ++seq;
    getCurrentPosition(ok, err, opts);   // 首帧同样异步，绝不同步回调
    schedule(id, ok);
    return id;
  }, "watchPosition");

  var mock = Object.create(Geolocation.prototype);
  Object.defineProperties(mock, {
    getCurrentPosition: {
      value: getCurrentPosition, writable: true, enumerable: true, configurable: true
    },
    watchPosition: {
      value: watchPosition, writable: true, enumerable: true, configurable: true
    },
    clearWatch: {
      value: clearWatch, writable: true, enumerable: true, configurable: true
    }
  });

  // ---- 3. Rust 侧的坐标更新通道 ----
  // 用一条名字随机的 CustomEvent：页面上既不会有怪全局，也不会有原型上的多余属性
  // （`Object.getOwnPropertyNames(Geolocation.prototype)` / `Object.keys(window)`
  // 都翻不出东西），而且事件监听器从页面 JS 里根本枚举不到。
  var CHAN = "__QQ_CHAN__";
  try {
    window.addEventListener(CHAN, asNative(function (e) {
      var d = e && e.detail;
      if (!d || typeof d.lat !== "number" || typeof d.lng !== "number") { cur = null; return; }
      cur = { lat: d.lat, lng: d.lng };
      reseed();
    }), false);
  } catch (e) {}

  // ---- 4. 覆盖 navigator.geolocation 的 getter ----
  // 挂 Navigator.prototype 而不是 navigator 实例：真实实现就是原型上的可枚举
  // 访问器，挂实例会让 Object.getOwnPropertyNames(navigator) 多出一项。
  var geoGetter = asNative(function () { return cur === null ? real : mock; }, "get geolocation");
  try {
    Object.defineProperty(Object.getPrototypeOf(navigator) || Navigator.prototype, "geolocation", {
      get: geoGetter, enumerable: true, configurable: true
    });
  } catch (e) {
    try {
      Object.defineProperty(navigator, "geolocation", { get: geoGetter, configurable: true });
    } catch (e2) {}
  }

  // ---- 5. 权限状态必须和「拿得到坐标」自洽 ----
  // 现在页面查 permissions 得到 granted；模拟关闭时整条链路直接交还原生实现。
  try {
    var perms = navigator.permissions;
    if (perms && typeof perms.query === "function") {
      var origQuery = perms.query;
      var query = asNative(function query(desc) {
        if ((!desc || desc.name !== "geolocation") || cur === null) {
          return origQuery.apply(perms, arguments);
        }
        return new Promise(function (resolve) {
          setTimeout(function () {
            if (typeof PermissionStatus === "undefined") {
              resolve({ state: "granted" });
              return;
            }
            var st = Object.create(PermissionStatus.prototype);
            Object.defineProperties(st, {
              state: {
                get: asNative(function () { return cur === null ? "prompt" : "granted"; }, "get state"),
                enumerable: true, configurable: true
              },
              name: { value: "geolocation", enumerable: true, configurable: true },
              onchange: { value: null, writable: true, enumerable: true, configurable: true }
            });
            resolve(st);
          }, 20 + rand() * 80);
        });
      }, "query");
      Object.defineProperty(perms, "query", {
        value: query, writable: true, enumerable: true, configurable: true
      });
    }
  } catch (e) {}
})();
"##;

pub(crate) const MARK_PROBE_JS: &str = "(function(){window.__qqBeat=Date.now();var a=[window.__qqFillReq===true,window.__qqSize||'',window.__qqCmd||'',location.href,window.__qqCertBoot===true,window.__qqDumpReq===true,window.__qqProbeReq===true,window.__qqGlowOn===true];window.__qqSize='';window.__qqCmd='';window.__qqDumpReq=false;window.__qqProbeReq=false;return a;})()";

pub(crate) const PAGE_FETCH_JS: &str = r#"
(function (url) {
  var state = { done: false, ok: false, error: "", data: "" };
  window.qqFetchState = state;
  fetch(url, { credentials: "include" })
    .then(function (resp) {
      if (!resp.ok) throw new Error("HTTP " + resp.status);
      return resp.blob();
    })
    .then(function (blob) {
      var reader = new FileReader();
      reader.onload = function () {
        state.data = String(reader.result || "");
        state.done = true;
        state.ok = true;
      };
      reader.onerror = function () {
        state.error = "读取附件内容失败";
        state.done = true;
      };
      reader.readAsDataURL(blob);
    })
    .catch(function (e) {
      state.error = String((e && e.message) || e);
      state.done = true;
    });
  return "started";
})(__URL__)
"#;

pub(crate) const PAGE_ATTACH_URL_JS: &str = r#"
(function (objectId) {
  var state = { done: false, ok: false, error: "", url: "", name: "" };
  window.qqAttachUrl = state;
  fetch("/ananas/status/" + encodeURIComponent(objectId), { credentials: "include" })
    .then(function (resp) {
      if (!resp.ok) throw new Error("HTTP " + resp.status);
      return resp.json();
    })
    .then(function (info) {
      if (!info || !info.download) throw new Error("状态接口没有返回 download");
      state.url = String(info.download);
      state.name = String(info.filename || "");
      state.done = true;
      state.ok = true;
    })
    .catch(function (e) {
      state.error = String((e && e.message) || e);
      state.done = true;
    });
  return "started";
})(__OID__)
"#;

pub(crate) const CERT_REPORT_JS: &str = r#"
(function (lines) {
  var box = document.getElementById("__qqReport");
  if (!box) {
    box = document.createElement("div");
    box.id = "__qqReport";
    box.style.cssText = "position:fixed;right:12px;bottom:12px;z-index:2147483646;max-width:340px;max-height:46vh;overflow:auto;padding:12px 14px;border-radius:12px;background:rgba(8,14,11,.94);border:1px solid rgba(61,220,151,.35);color:#d8ffe9;font:12px/1.7 Consolas,monospace;white-space:pre-wrap;box-shadow:0 10px 30px -12px #000";
    document.body.appendChild(box);
  }
  box.textContent = lines.join("\n");
  box.style.display = "block";
  return { ok: true };
})(__LINES__)
"#;

pub(crate) const INJECT_BUTTON_JS: &str = r#"
(() => {
  if (window.__qingqianDoneButton) return;
  window.__qingqianDoneButton = true;
  const b = document.createElement('button');
  b.textContent = '验证完成，返回青签';
  b.style.cssText = 'position:fixed;right:16px;bottom:16px;z-index:2147483647;padding:10px 16px;border:0;border-radius:10px;background:#2563eb;color:#fff;font-size:14px;box-shadow:0 4px 12px rgba(0,0,0,.2)';
  b.onclick = () => { document.title = '__QINGQIAN_CAPTCHA_DONE__'; };
  document.body.appendChild(b);
})();
"#;
