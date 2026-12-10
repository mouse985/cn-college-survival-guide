import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import InterviewOverlay from "./components/InterviewOverlay";
import WatchOverlayWindow from "./components/WatchOverlayWindow";
import UpdateGate from "./components/UpdateGate";

const root = ReactDOM.createRoot(document.getElementById("root") as HTMLElement);

// 远程面试助手的悬浮窗复用同一份前端产物：Rust 侧建窗时注入这个标记，
// 这里只渲染悬浮内容，不挂 App / UpdateGate——否则悬浮窗会跑一遍
// 登录自检和版本校验，既浪费请求，也会在透明窗口里闪出登录页。
if ((window as unknown as { __interviewOverlay?: boolean }).__interviewOverlay === true) {
  root.render(<InterviewOverlay />);
} else if ((window as unknown as { __watchOverlay?: boolean }).__watchOverlay === true) {
  // PC 答题系统悬浮窗：独立置顶窗口（watch_overlay.rs 建窗注入标记）
  root.render(<WatchOverlayWindow />);
} else {
  root.render(
    <React.StrictMode>
      <App />
      {/* 版本校验挂在导航之外：未登录 / 已登录都要先过这一关 */}
      <UpdateGate />
    </React.StrictMode>,
  );
}
