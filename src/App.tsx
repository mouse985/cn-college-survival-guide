import { useCallback, useEffect, useRef, useState } from "react";
import { exit, onBackButtonPress } from "@tauri-apps/api/app";
import { listen } from "@tauri-apps/api/event";
import { DialogHost, alertDialog, confirmDialog } from "./dialog";
import type { AccountInfo, AuthStatus, Platform, SignCourseContext } from "./types";
import {
  openBrowser,
  hideToTray,
  takePendingBrowserPlatform,
  takePendingSignNotice,
  userLogout,
  userStatus,
} from "./api";
import { runBackHandlers } from "./backNav";
import { setCurrentAccount } from "./qqstore";
import AccountDetail from "./views/AccountDetail";
import AccountsPage from "./views/AccountsPage";
import Login from "./views/Login";
import PlatformPicker from "./views/PlatformPicker";
import CampusRun from "./views/CampusRun";
import AgentConfig from "./views/AgentConfig";
import ResearchAssistant from "./views/ResearchAssistant";
import PyPackages from "./views/PyPackages";
import TerminalPage from "./views/Terminal";
import SignDesk from "./views/SignDesk";
// 停用的页面不导入，避免视图和专用样式进入前端产物。
// import SystemLocation from "./views/SystemLocation";
// import NetBlock from "./views/NetBlock";
// import XiaoyuanWrite from "./views/XiaoyuanWrite";
import AdGuard from "./views/AdGuard";

import InterviewAssistant from "./views/InterviewAssistant";
import RenCaiYaPending from "./views/RenCaiYaPending";
import RenCaiYaStudy from "./views/RenCaiYaStudy";
import RenCaiYaCert from "./views/RenCaiYaCert";
import PermissionGate from "./components/PermissionGate";
import "./styles.css";

type Tab = "home" | "sign" | "study" | "homework" | "cert";

/** 首页路由：平台选择 → 平台账号页 → 账号信息；校园跑与平台同级 */
type HomeRoute =
  | { name: "platforms" }
  | { name: "campus-run" }
  | { name: "agents" }
  | { name: "agent-answer" }
  | { name: "agent-interview" }
  | { name: "agent-research" }
  | { name: "agent-research-settings" }
  | { name: "py-packages" }
  | { name: "terminal" }
  // | { name: "system-location" }
  // | { name: "netblock" }
  | { name: "ad-guard" }
  // | { name: "xiaoyuan-write" }
  | { name: "interview" }
  | { name: "accounts"; platform: Platform }
  | { name: "account"; platform: Platform; account: AccountInfo };

export default function App() {
  const [tab, setTab] = useState<Tab>("home");
  // 学习通账号列表由账号页上抛，签到台（代签）共用
  const [accounts, setAccounts] = useState<AccountInfo[]>([]);
  const [route, setRoute] = useState<HomeRoute>({ name: "platforms" });
  const [researchOpened, setResearchOpened] = useState(false);
  // 配置缺失主动提示：任何智能体入口发现「还没有配置 API」时弹引导卡，按钮跳对应配置页
  const [needsSetup, setNeedsSetup] = useState<{ agent: string; message: string } | null>(null);
  useEffect(() => {
    const onNeedsSetup = (e: Event) => {
      const d = (e as CustomEvent<{ agent: string; message: string }>).detail;
      if (d && d.agent) setNeedsSetup(d);
    };
    window.addEventListener("qingqian:needs-setup", onNeedsSetup);
    return () => window.removeEventListener("qingqian:needs-setup", onNeedsSetup);
  }, []);
  /** agent 标识 → 对应智能体的配置页路由 */
  const jumpToAgentSettings = (agent: string) => {
    if (agent === "research") setRoute({ name: "agent-research-settings" });
    else if (agent === "answer") setRoute({ name: "agent-answer" });
    else if (agent === "interview") setRoute({ name: "agent-interview" });
    setNeedsSetup(null);
  };
  // 点击系统通知带进来的签到 key
  const [pendingKey, setPendingKey] = useState<string | null>(null);
  /**
   * 课程页「签到台 · 本课程」带进来的上下文。
   *
   * 有值时签到台把扫描范围锁在这门课，并直接用 `scan` 铺开列表，不再重扫；
   * 消费一次后清空，从底部「签到」进入时仍是默认的全局范围。
   */
  const [signCourse, setSignCourse] = useState<SignCourseContext | null>(null);
  // 青签账号登录态：null = 还在自检，不能先渲染主界面（否则会闪一下再跳登录页）
  const [auth, setAuth] = useState<AuthStatus | null>(null);
  const [authError, setAuthError] = useState<string | null>(null);

  // 启动自检：读本地会话，令牌快到期时后端顺带续期
  useEffect(() => {
    let alive = true;
    userStatus()
      .then((status) => {
        if (alive) setAuth(status);
      })
      .catch((e) => {
        if (!alive) return;
        // 自检失败（auth.json 损坏 / 数据目录不可写）不能当成已登录，
        // 但也不能静默吞掉，把原因带到登录页展示
        setAuthError(String(e));
        setAuth({ loggedIn: false, user: null });
      });
    return () => {
      alive = false;
    };
  }, []);

  // 登录态确定后同步「当前账号」到本地存储前缀：所有界面状态按账号分开存，
  // 悬浮窗等独立窗口读同一个键，保证和主窗口用同一套前缀
  useEffect(() => {
    if (auth === null) return;
    setCurrentAccount(auth.user?.id ?? null);
  }, [auth]);

  // 通知栏点击 → 打开 App 后直接进对应平台的通知页，并自动打开那一条
  useEffect(() => {
    let alive = true;
    const check = async () => {
      try {
        // 安卓内置浏览器地址栏输入 qq学习通 / qq博思：回到对应平台的账号卡片页
        const jump = await takePendingBrowserPlatform();
        if (!alive) return;
        if (jump !== null) {
          const platform: Platform = jump === "rencaiya" ? "rencaiya" : "chaoxing";
          setTab("home");
          setRoute({ name: "accounts", platform });
          return;
        }
        const key = await takePendingSignNotice();
        if (!alive || key === null) return;
        const platform: Platform = key.startsWith("rencaiya:") ? "rencaiya" : "chaoxing";
        setPendingKey(key);
        setRoute({ name: "accounts", platform });
        setTab("sign");
      } catch (e) {
        console.error(e);
      }
    };
    void check();
    const onVisible = () => {
      if (document.visibilityState === "visible") void check();
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      alive = false;
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, []);

  useEffect(() => {
    if (tab === "home" && route.name === "agent-research") setResearchOpened(true);
  }, [tab, route.name]);

  // 浏览器地址栏本地导航（qq学习通 / qq博思）：回主窗口对应的账号卡片页
  useEffect(() => {
    const unlisten = listen<string>("app://platform", (event) => {
      const platform: Platform = event.payload === "rencaiya" ? "rencaiya" : "chaoxing";
      setTab("home");
      setRoute({ name: "accounts", platform });
    });
    return () => {
      void unlisten.then((off) => off());
    };
  }, []);

  // 桌面端：任务在跑时关闭窗口会被后端拦下。这里必须让用户看到原因，
  // 否则「点关闭没反应」会被当成软件卡死。
  useEffect(() => {
    const unlisten = listen("app-close-blocked", () => {
      void alertDialog({
        title: "窗口关闭被拦下",
        message: "后台任务还在进行，已阻止关闭窗口。\n\n可以点「收入托盘」让任务继续在后台跑，托盘菜单里再唤回窗口。",
      });
    });
    return () => {
      void unlisten.then((off) => off());
    };
  }, []);

  // 返回键逐级回退：浮层 → 底部页签 → 账号详情 → 平台账号页 → 退出
  // 监听回调只注册一次，所以用 ref 拿最新的导航状态，避免闭包读到旧值
  const backState = useRef({ tab, route });
  backState.current = { tab, route };
  // 登录页不属于导航栈：未登录时按返回键应该直接退出，而不是去动底下的旧路由
  const authState = useRef<AuthStatus | null>(auth);
  authState.current = auth;

  useEffect(() => {
    let disposed = false;
    let unregister: (() => void) | null = null;
    onBackButtonPress(() => {
      // 页面内的浮层（地图、签到码弹窗）优先消费返回
      if (runBackHandlers()) return;

      const a = authState.current;
      if (a === null || !a.loggedIn) {
        void exit(0);
        return;
      }

      const s = backState.current;
      if (s.tab !== "home") {
        // 签到台 / 未完成作业都是叠在平台页上的子页，返回先回首页
        setTab("home");
        return;
      }
      if (
        s.route.name === "campus-run" ||
        s.route.name === "agents" ||
        s.route.name === "ad-guard"
        // || s.route.name === "xiaoyuan-write"
      ) {
        setRoute({ name: "platforms" });
        return;
      }
      // 智能体配置页回退到智能体列表，而不是直接跳回平台页
      if (
        s.route.name === "agent-answer" ||
        s.route.name === "agent-interview" ||
        s.route.name === "agent-research-settings"
      ) {
        setRoute({ name: "agents" });
        return;
      }
      if (s.route.name === "account") {
        setRoute({ name: "accounts", platform: s.route.platform });
        return;
      }
      if (s.route.name === "accounts") {
        setRoute({ name: "platforms" });
        return;
      }
      // 已经在最外层（平台选择页），再按返回才真正退出
      void exit(0);
    })
      .then((listener) => {
        if (disposed) void listener.unregister();
        else unregister = () => void listener.unregister();
      })
      .catch((e) => console.error("注册返回键监听失败", e));
    return () => {
      disposed = true;
      unregister?.();
    };
  }, []);

  // pending 通知只消费一次：签到台选中后立刻清掉，否则每次进「签到」都会被拉回那条旧签到。
  // 必须放在下面两个提前 return 之前——Hook 不能因为登录态不同而少调或多调，
  // 否则 React 会抛 #310（Rendered more hooks than during the previous render）并卸载整棵树。
  const clearPendingKey = useCallback(() => setPendingKey(null), []);

  // 自检中：先给一个占位，避免主界面闪一下再被登录页替换
  if (auth === null) {
    return (
      <div className="app">
        <div className="empty">
          <div className="spinner" />
          <p>正在检查登录状态…</p>
        </div>
      </div>
    );
  }

  // 强制门禁：未登录只渲染登录页，主界面的权限申请、后台监听全部不启动
  if (!auth.loggedIn || auth.user === null) {
    return <Login initialError={authError} onLoggedIn={setAuth} />;
  }

  const me = auth.user;

  /** 退出登录：只清本地会话，学习通 / 博思凭证与后台任务都不受影响 */
  const handleLogout = async () => {
    const ok = await confirmDialog({
      title: "退出登录",
      message: `退出当前账号 ${me.username}？\n已添加的学习通 / 博思账号不会被删除。`,
      confirmText: "退出",
    });
    if (!ok) return;
    try {
      await userLogout();
      setTab("home");
      setRoute({ name: "platforms" });
      setAuth({ loggedIn: false, user: null });
    } catch (e) {
      console.error(e);
      void alertDialog({ message: String(e) });
    }
  };

  const renderHome = () => {
    switch (route.name) {
      case "campus-run":
        return <CampusRun onBack={() => setRoute({ name: "platforms" })} />;
      case "agents":
        return <AgentConfig onBack={() => setRoute({ name: "platforms" })} />;
      case "agent-answer":
        return <AgentConfig initial="solver" onBack={() => setRoute({ name: "agents" })} />;
      case "agent-interview":
        return <AgentConfig initial="interview" onBack={() => setRoute({ name: "agents" })} />;
      case "agent-research":
        return null;
      case "agent-research-settings":
        return <AgentConfig initial="research" onBack={() => setRoute({ name: "agents" })} />;
      case "py-packages":
        return <PyPackages onBack={() => setRoute({ name: "platforms" })} />;
      case "terminal":
        return <TerminalPage onBack={() => setRoute({ name: "platforms" })} />;
      // case "system-location":
      //   return <SystemLocation onBack={() => setRoute({ name: "platforms" })} />;
      // case "netblock":
      //   return <NetBlock onBack={() => setRoute({ name: "platforms" })} />;
      case "ad-guard":
        return <AdGuard onBack={() => setRoute({ name: "platforms" })} />;
      // case "xiaoyuan-write":
      //   return <XiaoyuanWrite onBack={() => setRoute({ name: "platforms" })} />;
      case "interview":
        return (
          <InterviewAssistant
            onBack={() => setRoute({ name: "platforms" })}
            onOpenAgentConfig={() => setRoute({ name: "agent-interview" })}
          />
        );
      case "accounts":
        return (
          <AccountsPage
            platform={route.platform}
            onBack={() => setRoute({ name: "platforms" })}
            onOpen={(account) =>
              setRoute({ name: "account", platform: route.platform, account })
            }
            onAccounts={setAccounts}
          />
        );
      case "account":
        return (
          <AccountDetail
            platform={route.platform}
            account={route.account}
            onBack={() => setRoute({ name: "accounts", platform: route.platform })}
            onOpenSignDesk={(ctx) => {
              setSignCourse(ctx);
              setTab("sign");
            }}
          />
        );
      default:
        return (
          <PlatformPicker
            user={me}
            onLogout={() => void handleLogout()}
            onSelect={(platform) => {
              setTab("home");
              setRoute({ name: "accounts", platform });
            }}
            onCampusRun={() => {
              setTab("home");
              setRoute({ name: "campus-run" });
            }}
            onBrowser={() => {
              // 独立窗口，不占用主界面路由；失败要让用户看到原因，不能静默
              void openBrowser().catch((e) => void alertDialog({ message: String(e) }));
            }}
            onPackages={() => {
              setTab("home");
              setRoute({ name: "py-packages" });
            }}
            onTerminal={() => {
              setTab("home");
              setRoute({ name: "terminal" });
            }}
            onAgentSettings={() => {
              setTab("home");
              setRoute({ name: "agents" });
            }}
            /* onSystemLocation={() => {
              setTab("home");
              setRoute({ name: "system-location" });
            }} */
            /* onNetBlock={() => {
              setTab("home");
              setRoute({ name: "netblock" });
            }} */
            onAdGuard={() => {
              setTab("home");
              setRoute({ name: "ad-guard" });
            }}
            /* onXiaoyuanWrite={() => {
              setTab("home");
              setRoute({ name: "xiaoyuan-write" });
            }} */
            onResearch={() => {
              setTab("home");
              setRoute({ name: "agent-research" });
            }}
            onInterview={() => {
              setTab("home");
              setRoute({ name: "interview" });
            }}
            onHideToTray={() => {
              // 收入托盘：任务继续在后台跑，托盘菜单里点「显示主窗口」唤回
              void hideToTray().catch((e) => void alertDialog({ message: String(e) }));
            }}
          />
        );
    }
  };

  // 底部栏跟着「具体账号」走：只有从账号卡片进入详情页后才出现。
  // 平台账号列表页（还没选定账号）不显示——那里的签到台不知道该代表哪个账号，
  // 多账号时会把别人的活动混进同一屏。
  const currentPlatform: Platform | null =
    route.name === "accounts" || route.name === "account" ? route.platform : null;
  const tabbarVisible = route.name === "account";
  // 从哪张账号卡片进来的，签到台就默认用哪个账号
  const entryUid = route.name === "account" ? route.account.uid : null;

  const researchActive = tab === "home" && route.name === "agent-research";

  return (
    <div className={`app${researchActive ? " app-research" : ""}`}>
      {tab === "home" && renderHome()}

      {researchOpened && (
        <div
          style={{
            display: researchActive ? "contents" : "none",
          }}
        >
          <ResearchAssistant onBack={() => setRoute({ name: "platforms" })} />
        </div>
      )}

      {/* 签到台：位置 / 手势 / 博思签到码 / 监控通知都收在这一页 */}
      {tab === "sign" && currentPlatform !== null && (
        <SignDesk
          platform={currentPlatform}
          accounts={accounts}
          initialUid={entryUid}
          focusKey={pendingKey}
          onFocusConsumed={clearPendingKey}
          course={signCourse}
          onCourseConsumed={() => setSignCourse(null)}
        />
      )}

      {/* 人才呀刷课：绑定当前账号卡片，页面内不再切换用户 */}
      {tab === "study" && route.name === "account" && route.platform === "rencaiya" && (
        <RenCaiYaStudy account={route.account} />
      )}

      {/* 人才呀未完成作业：绑定当前账号卡片，页面内不再切换用户 */}
      {tab === "homework" && route.name === "account" && route.platform === "rencaiya" && (
        <RenCaiYaPending key={route.account.uid} account={route.account} />
      )}

      {/* 人才呀课程认证：跨课程列表，筛选与分页都由服务端完成。
          账号绑定入口卡片——修复「点 A 卡片、认证却用第一个可用账号」 */}
      {tab === "cert" && route.name === "account" && route.platform === "rencaiya" && (
        <RenCaiYaCert key={route.account.uid} account={route.account} />
      )}

      {/* 启动权限自检：保活相关的开关缺一个，后台就会在十来分钟后被系统收走 */}
      <PermissionGate />

      {tabbarVisible && currentPlatform !== null && (
        <nav className="tabbar">
          <button
            className={`tab-btn${tab === "home" ? " on" : ""}`}
            aria-label="首页"
            // 底部栏只在账号详情页出现，路由已经是这个账号，直接切回详情即可。
            // 原来这里会退回平台选择页——那样一点「首页」就把账号上下文丢了，
            // 底部栏也跟着消失。
            onClick={() => setTab("home")}
          >
            <svg viewBox="0 0 24 24" aria-hidden="true">
              <path d="M3 10.5 12 3l9 7.5" />
              <path d="M5.5 9.5V21h13V9.5" />
            </svg>
            <span className="lb">首页</span>
          </button>
          <button
            className={`tab-btn${tab === "sign" ? " on" : ""}`}
            aria-label="签到"
            onClick={() => {
              // 从底部栏进签到台一律回到全局范围，不继承上次课程页带进来的课程
              setSignCourse(null);
              setTab("sign");
            }}
          >
            <svg viewBox="0 0 24 24" aria-hidden="true">
              <rect x="4" y="4" width="16" height="17" rx="2.5" />
              <path d="M8 9.5h8M8 14h5" />
            </svg>
            <span className="lb">签到</span>
          </button>
          {currentPlatform === "rencaiya" && (
            <button
              className={`tab-btn${tab === "study" ? " on" : ""}`}
              aria-label="人才呀刷课"
              onClick={() => setTab("study")}
            >
              <svg viewBox="0 0 24 24" aria-hidden="true">
                <rect x="4" y="5" width="16" height="14" rx="2" />
                <path d="M10 9.5l5 2.5-5 2.5z" />
              </svg>
              <span className="lb">刷课</span>
            </button>
          )}
          {currentPlatform === "rencaiya" && (
            <button
              className={`tab-btn${tab === "homework" ? " on" : ""}`}
              aria-label="未完成作业"
              onClick={() => setTab("homework")}
            >
              <svg viewBox="0 0 24 24" aria-hidden="true">
                <path d="M6 3.5h9l4 4V20.5H6z" />
                <path d="M9 12h7M9 16h4" />
              </svg>
              <span className="lb">作业</span>
            </button>
          )}
          {currentPlatform === "rencaiya" && (
            <button
              className={`tab-btn${tab === "cert" ? " on" : ""}`}
              aria-label="课程认证"
              onClick={() => setTab("cert")}
            >
              <svg viewBox="0 0 24 24" aria-hidden="true">
                <circle cx="12" cy="9.5" r="5" />
                <path d="M8.5 14 7 21l5-2.5 5 2.5-1.5-7" />
              </svg>
              <span className="lb">认证</span>
            </button>
          )}
        </nav>
      )}

      {/* 统一对话框宿主：全应用的 alert/confirm/prompt 都经这里渲染 */}
      <DialogHost />

      {/* 配置缺失引导卡：全局遮罩，点「配置 API」跳对应智能体的配置页 */}
      {needsSetup && (
        <div className="needs-setup-mask" role="dialog" aria-modal="true" onClick={() => setNeedsSetup(null)}>
          <div className="needs-setup-card" onClick={(e) => e.stopPropagation()}>
            <div className="needs-setup-icon">⚙️</div>
            <h3>需要先完成配置</h3>
            <p>{needsSetup.message}</p>
            <div className="needs-setup-actions">
              <button type="button" onClick={() => setNeedsSetup(null)}>
                稍后再说
              </button>
              <button type="button" className="primary" onClick={() => jumpToAgentSettings(needsSetup.agent)}>
                配置 API
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
