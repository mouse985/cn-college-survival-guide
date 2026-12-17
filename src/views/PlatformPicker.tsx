import { useEffect, useState } from "react";
import type { AuthUser, Platform } from "../types";
import PlatformCard from "../components/PlatformCard";
import WhatsNew from "../components/WhatsNew";
import { isAndroidClient, pythonEnv } from "../api";

interface Props {
  /** 当前登录的青签账号 */
  user: AuthUser;
  onSelect: (platform: Platform) => void;
  onCampusRun: () => void;
  /** 内置浏览器：必应搜索 + 网页内常驻 AI 答题 */
  onBrowser: () => void;
  /** 包管理：智能体做题用的共享 Python 依赖（仅桌面端） */
  onPackages: () => void;
  /** 终端：codex 执行栈 + 沙箱的持久会话（仅桌面端） */
  onTerminal: () => void;
  /** 智能体列表：答题助手、面试助手各自的配置页入口 */
  onAgentSettings: () => void;
  /** 系统级定位：LAF 能力探测与提权通道（仅桌面端） */
  onSystemLocation: () => void;
  /** 禁网工具：对指定 exe 加防火墙 block 规则（仅 Windows 桌面端） */
  onNetBlock: () => void;
  /** 防广告守卫：无障碍读屏 + 代点跳过（仅安卓端） */
  onAdGuard: () => void;
  /** 远程面试助手：隐藏窗口 + 全穿透悬浮窗（仅 Windows 桌面端） */
  onInterview: () => void;
  /** 校园撰写：docx → 手写稿 PDF（桌面端走 Word COM，安卓端走纯 Rust 解析） */
  onXiaoyuanWrite: () => void;
  /** 科研助手：文献检索 · 引文 · 本地知识库的对话入口 */
  onResearch: () => void;
  onLogout: () => void;
  /** 桌面端：把主窗口收进系统托盘，任务继续在后台跑（安卓不显示这个入口） */
  onHideToTray: () => void;
}

/** 首页第一步：选择平台 */
export default function PlatformPicker({
  user,
  // onSelect：平台入口前端关闭（改由浏览器地址栏 qq学习通 / qq博思 进入），恢复时还原解构与下方注释块
  // onCampusRun：校园跑入口暂时关闭（接口保留），恢复时还原解构与下方注释块
  onBrowser,
  onPackages,
  onTerminal,
  onAgentSettings,
  onSystemLocation,
  onNetBlock,
  onAdGuard,
  onInterview,
  onXiaoyuanWrite,
  onResearch,
  onLogout,
  onHideToTray,
}: Props) {
  // 安卓没有共享依赖目录（依赖随 APK 打包），后端返回 null 时整张卡不出现
  const [hasPackages, setHasPackages] = useState(false);

  useEffect(() => {
    let alive = true;
    void pythonEnv()
      .then((view) => {
        if (alive) setHasPackages(view !== null);
      })
      .catch(() => {
        if (alive) setHasPackages(false);
      });
    return () => {
      alive = false;
    };
  }, []);

  return (
    <div className="page qx-platform">
      <header className="qx-phd">
        <div className="qx-phd-main">
          <h1 className="qx-brand">青签</h1>
          <p className="qx-brand-sub">大学生求生指南 · 选择要登录的平台</p>
        </div>
        {/* 桌面端：窗口没有关闭按钮，收起走托盘；安卓没有系统托盘，不出现 */}
        {!navigator.userAgent.includes("Android") && (
          <button
            className="qx-tray"
            type="button"
            onClick={onHideToTray}
            title="收入托盘，任务继续在后台跑"
          >
            收入托盘
          </button>
        )}
        <button className="qx-user" type="button" onClick={onLogout} title="退出登录">
          <span className="qx-user-ava">{user.username.trim().slice(0, 1) || "青"}</span>
          <span className="qx-user-txt">
            <span className="qx-user-nm">{user.username}</span>
            <span className="qx-user-exit">退出</span>
          </span>
        </button>
      </header>

      <section className="qx-grp">
        <div className="qx-grp-hd">
          <h3>平台入口</h3>
          <span className="qx-grp-rule" />
        </div>
        <div className="qx-grid3">
          {/* 学习通、人才呀博思入口前端关闭：改由浏览器地址栏输入 qq学习通 / qq博思 进入。
              恢复时还原下面两张卡，并恢复上方解构里的 onSelect。
          <PlatformCard
            badge="CX"
            name="学习通"
            note="手机号 + 密码网页登录"
            variant="plat"
            onOpen={() => onSelect("chaoxing")}
          />
          <PlatformCard
            badge="IMS"
            name="人才呀博思 2.0"
            note="原始网页登录 · 登录后自动返回"
            variant="plat"
            onOpen={() => onSelect("rencaiya")}
          />
          */}
          {!isAndroidClient() && (
            <PlatformCard
              badge="面"
              name="远程面试助手"
              note="隐藏窗口 · 全穿透悬浮窗"
              variant="plat"
              onOpen={onInterview}
            />
          )}
          <PlatformCard
            badge="研"
            name="科研助手"
            note="文献检索 · 引文网络 · Lean/Python 验证"
            variant="plat"
            className="qx-entry-research"
            onOpen={onResearch}
          />
        </div>
      </section>

      <section className="qx-grp">
        <div className="qx-grp-hd">
          <h3>工具</h3>
          <span className="qx-grp-rule" />
        </div>
        <div className="qx-grid3">
          {/* 校园跑前端入口暂时关闭（后端能力保留，随时可恢复此卡片）
          {isAndroidClient() && (
            <PlatformCard
              badge="跑"
              name="校园跑"
              note="绘制路线 · 动态配速"
              variant="tool"
              onOpen={onCampusRun}
            />
          )} */}
          <PlatformCard
            badge="网"
            name="浏览器"
            note="必应搜索 · 屏蔽广告 · 页内 AI 答题"
            variant="tool"
            onOpen={onBrowser}
          />
          <PlatformCard
            badge="写"
            name="校园撰写"
            note="文档 → 手写稿 PDF · 框选保留区"
            variant="tool"
            onOpen={onXiaoyuanWrite}
          />
          {!isAndroidClient() && (
            <PlatformCard
              badge="定"
              name="系统定位"
              note="LAF 能力探测 · 提权通道"
              variant="tool"
              onOpen={onSystemLocation}
            />
          )}
          {!isAndroidClient() && (
            <PlatformCard
              badge="断"
              name="禁网工具"
              note="指定程序断网 · 热开关随时恢复"
              variant="tool"
              onOpen={onNetBlock}
            />
          )}
          {hasPackages && (
            <PlatformCard
              badge="包"
              name="包管理"
              note="共享 Python 依赖 · 装一次全局复用"
              variant="tool"
              onOpen={onPackages}
            />
          )}
          {!isAndroidClient() && (
            <PlatformCard
              badge="终"
              name="终端"
              note="沙箱命令行 · 持久会话"
              variant="tool"
              onOpen={onTerminal}
            />
          )}
          {isAndroidClient() && (
            <PlatformCard
              badge="广"
              name="防广告"
              note="开屏自动跳过 · 摇一摇抢时间窗"
              variant="tool"
              onOpen={onAdGuard}
            />
          )}
        </div>
      </section>

      {/* 与平台入口、工具同级：点进去是智能体列表，再选具体智能体配置 */}
      <section className="qx-grp">
        <div className="qx-grp-hd">
          <h3>智能体</h3>
          <span className="qx-grp-rule" />
        </div>
        <div className="qx-grid3">
          <PlatformCard
            badge="AI"
            name="智能体配置"
            note="答题助手 · 面试助手 · 科研助手，各自一套模型与技能卡"
            variant="agent"
            wide
            onOpen={onAgentSettings}
          />
        </div>
      </section>

      {/* 启动时的更新日志弹窗：每进程只弹一次，数据复用版本接口 */}
      <WhatsNew />
    </div>
  );
}
