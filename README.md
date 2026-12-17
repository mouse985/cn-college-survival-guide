<div align="center">

# 青签

**把重复的校园操作交给工具，把时间留给真正要学的东西。**

课程签到 · 作业作答 · 文档手写化 · 远程面试助手

![License](https://img.shields.io/badge/License-PolyForm--Noncommercial_1.0.0-A8443A)
![Platform](https://img.shields.io/badge/平台-Windows_·_Android-2E7D5F)
![Stack](https://img.shields.io/badge/Tauri_2-React_19_·_Rust-24C8DB)

</div>

![青签首页](assets/readme/app-home.png)

## 这是什么

青签是一个基于 **Tauri 2 + React + Rust** 的桌面端校园助手。它把散落在各个平台上的高频操作收进同一个窗口：看课程、处理签到、做作业、整理资料，甚至把一份 Word 讲义直接变成一份手写稿。

数据与请求都在本机完成，登录凭证本地加密保存；能离线做的事绝不联网。

## 功能一览

| 模块 | 能做什么 |
|---|---|
| **学习通** | 手机号 + 密码网页登录，课程、活动、签到、作业/考试集中管理 |
| **人才呀博思 2.0** | 原始网页登录，登录后自动返回，作业与问卷在本地处理 |
| **智能答题** | 章节答题、作业、考试、问卷、随堂练习共用一个答题智能体，支持文字 / DOCX / PNG 交付 |
| **远程面试助手** | 隐藏窗口 + 全穿透悬浮窗，面试时把答案贴在屏幕上 |
| **校园撰写** | 文档（docx / doc / rtf / odt / txt / wps / pdf）→ 手写稿 PDF：正选、反选、错别字禁区三种框选，支持涂改、整齐度、墨色浓淡，文字墨色跟随原文颜色 |
| **内置浏览器** | 必应搜索、网页内常驻 AI 答题，屏蔽广告 |
| **系统定位** | LAF 能力探测与提权通道，位置签到网络直发 |
| **智能体配置** | 答题助手与面试助手各自一套模型、提示词与技能卡 |
| **打包与日志** | 端内 Python 依赖管理、结构化诊断日志，便于定位问题 |

## 亮点

- **一个智能体，六个入口**：章节答题、作业考试、博思作业、问卷、随堂练习、网页通用输入共用同一个无状态答题智能体——哑铃型架构（多输入口 → 单智能体 → 多输出口），能力靠工具与技能卡扩展，接入新场景只写适配器，不碰核心循环。
- **全链路真流式**：模型的思考、工具调用、参数、回执逐段透传到悬浮窗并打字机式逐字渲染；PC 端是跨软件置顶的系统悬浮窗（卡片 / 胶囊 / 贴边细条三形态互相转换），Android 端是 Service 持有的系统级悬浮窗——「窗口在 ⇔ 任务在」双向强绑定。
- **Android 双进程保活**：刷课与答题队列跑在独立 `:core` 进程，主进程被划掉仍继续执行；前台服务 + 闹钟唤醒链，`START_NOT_STICKY` 下按队列依据精准复活。
- **手写引擎**：真实手写字形加密包 + 字符骨架拼装兜底，逐字缩放、抖动、墨色浓淡与浸蚀处理——Word / PDF 讲义一键变手写稿 PDF，墨色跟随原文颜色。
- **本地优先**：登录凭证本地加密保存，数据与请求都在本机完成，能离线做的事绝不联网。

## AI 浏览器接管（外部智能体接入指南）

内置浏览器对任意外部 AI 开放**标准 CDP（Chrome DevTools 协议）**接管：
`127.0.0.1:9223` 就是一台标准 Chromium 浏览器，全部 DevTools 能力读 + 写
全量开放——开页面、执行 JS、看请求读响应体、真实点击打字、截图、拦截改写，
一台顶全部，无需在青签里安装任何插件或 MCP 服务器。

MCP 工具随安装包自带（`<安装目录>\MCP\`），仓库里对应 `MCP/` 文件夹。

接入三步：

1. 启动青签（没运行时外部 AI 可自行拉起 `qingqian.exe --browser-daemon`）；
2. 让 AI 读 [`内置浏览器智能体接管.md`](内置浏览器智能体接管.md)——文档即说明书，
   含可运行的最小示例与全部命令速查；
3. 撞到登录墙时青签会自动把登录页弹给用户手动完成，AI 轮询等会话即可。

支持 MCP 的客户端（如 Trae）直连仓库 [`MCP/`](MCP/README.md) 文件夹里的
透明通道服务器——该文件夹自带零上下文安装指南；能自己写代码的 AI 直接读
接管文档即可。

## 界面

### 账号与课程

学习通 / 博思账号集中在一页，点账号进入课程列表。

![账号列表](assets/readme/app-accounts.png)

![课程列表](assets/readme/app-account.png)

### 签到

位置、手势、签到码统一收在签到台；没有教师位置时也能手动选点或直接网络直发。

![签到台](assets/readme/app-sign.png)

### 校园撰写

导入文档后，左栏是原稿，右栏是手写稿预览。玉绿框选正选、朱砂框选反选、靛蓝框选错别字禁区，框选完点「执行转写」。

![校园撰写](assets/readme/app-xiaoyuan.png)

手写稿可放大到 200% 检查笔锋、涂抹与错字禁区效果。

文字墨色跟随原稿：docx 直读原文的 `w:color`（精确原色，按阅读顺序对齐到 PDF 文本层）；PDF 输入从栅格采样色相并归一到钢笔墨水范围。读不到颜色时用黑色。

完整运行链路的交互式讲解见 [tools/xiaoyuan-dataflow.html](tools/xiaoyuan-dataflow.html)（浏览器打开，点击各计算节点可播放该步动画）；全流程演示视频：

![校园撰写 · 运行时全流程](assets/readme/xiaoyuan-dataflow.mp4)

![手写稿预览](assets/readme/app-xiaoyuan-zoom.png)

### 智能体

答题助手与面试助手各自一套模型、提示词与技能卡。

![智能体列表](assets/readme/app-agents.png)

![答题助手配置](assets/readme/app-settings.png)

### 系统定位

![系统定位](assets/readme/app-system.png)

### 远程面试助手

![远程面试助手](assets/readme/app-interview.png)

## 技术栈

- **前端**：React 19 + TypeScript + Vite，纯手写 CSS，无 UI 框架
- **后端**：Rust（Tauri 2），异步命令 + 独立 `:core` 进程承载队列与答题
- **文档处理**：MuPDF 解析与栅格化，自写最小 PDF 写入器
- **手写引擎**：真实手写字库 + 骨架拼装兜底，逐字缩放、抖动、墨色与浸蚀处理
- **安全**：本地会话加密、设备标识、字库加密包

## 快速开始

需要 **Node 20+**、**Rust stable**、**pnpm 或 npm**；「校园撰写」的 Word 文档（docx / doc / rtf / odt / txt / wps）解析依赖 Windows 自带的 Word COM，PDF 走 MuPDF。

```bash
# 安装依赖
npm install

# 启动完整应用（前端热更新 + Rust 增量编译）
npm run tauri dev

# 只启动前端（界面预览，不编译 Rust，后端能力不可用）
npm run dev
```

打包：

```bash
npm run tauri build
```

> 首次构建 Rust 依赖会花一些时间；之后增量编译通常在十几秒内完成。

### Android

需要 JDK 17 与 Android SDK（`ANDROID_HOME` 指向 SDK 目录）。仓库已含完整的 Tauri Android 工程（`src-tauri/gen/android`），无需再 init：

```bash
npx tauri android build --apk --target aarch64 --ci
```

端内 Python 运行时（Chaquopy 依赖、`pyroot`）与 `jniLibs` 由构建流程按需生成，首次安卓构建耗时较长属正常现象。

## 目录结构

```
src/                 React 前端（views / components / api）
src-tauri/           Tauri 主进程：业务命令 + 答题智能体（agent / agent_next / control）
  ├─ gen/android/    Android 工程：Kotlin 悬浮窗服务、刷课队列保活
  ├─ data/xiaoyuan/  校园撰写运行时字库：加密字形包 + 笔画骨架（随源码分发，可编译）
  └─ xiaoyuan/       校园撰写：解析器 + 手写转换器（独立 crate）
scripts/             端内 Python 运行时生成脚本与沙箱执行外壳
assets/readme/       README 截图
```

## 关于字库

手写字库是「校园撰写」的核心资产，以**加密包**形式随应用分发：字形按需解密、索引不含明文标签，磁盘上不存在可直接取用的散装图片。构建应用的安装包只携带加密后的 `.bin`，原始字形留作离线重建。

## 说明

- 本项目以 [PolyForm Noncommercial License 1.0.0](LICENSE) 授权：**仅供个人学习、研究与非商业用途**；任何商业用途（出售、付费服务、商业机构部署等）需另行取得作者书面授权。
- 手写字库为作者自有资产，以加密形式随源码分发；明文字形与建库工具链不在公开范围。
- 请遵守所在学校与各平台的用户协议，不要用于任何违规用途；使用产生的一切后果由使用者自行承担。

<div align="center">

**青签 · 少一点重复，多一点自己的时间**

</div>
