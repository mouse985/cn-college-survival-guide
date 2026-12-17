# 青签浏览器 MCP 安装与使用指南

> 给**没有任何上下文**的 AI 或人看的一页纸：这是什么、怎么装、装完能干什么。
> 深层协议细节（能力全景、命令速查）见 [`../内置浏览器智能体接管.md`](../内置浏览器智能体接管.md)。

## 一、这是什么

青签（qingqian）的内置浏览器对 AI 开放**完全接管**：AI 通过本文件夹的
MCP 服务器，获得一台**标准 Chromium 浏览器的全部读写能力**——开页面、
执行 JS、看请求读响应体、真实点击打字、截图、拦截改写请求、清存储、
伪造位置……对**任何网站**通用，没有为特定站点写的逻辑。

三个工具（透明通道，不做功能菜单）：

| 工具 | 作用 |
|---|---|
| `qingqian_targets` | 列出当前全部页面（id/标题/网址） |
| `qingqian_cdp` | **透传任意 CDP 指令**（DevTools 能干的都能点名干） |
| `qingqian_events` | 读事件流（页面发了什么请求、控制台、报错；带游标续读） |

## 二、前提（两件事都满足才能用）

1. **青签在运行**，且是带 CDP 端口的版本。验证：浏览器打开
   `http://127.0.0.1:9223/json/version` 能看到 JSON 即就绪。
   - 打不开 → 青签没运行（启动它，或让 AI 拉起 `qingqian.exe --browser-daemon`）
   - 或版本过旧（2026-12-15 之前编译的版本没有 9223 端口，需重新编译/更新安装包）
2. **本机有 Node.js ≥ 22**（`node --version` 验证）。只有走 MCP 方式才需要；
   会自己写代码的 AI 可以跳过 MCP 直接连 9223（见第四节）。

## 三、安装（外部 AI）

**通过安装包装的青签**：本文件夹已随安装自带，位于 `<青签安装目录>\MCP\`
（server.mjs + 本指南），直接用它配绝对路径，无需任何下载。

**从仓库使用**：本文件夹就在仓库里，同样直接配绝对路径。

在你的 AI 客户端的 MCP 配置里加一项（`server.mjs` 用**绝对路径**）：

```json
{
  "mcpServers": {
    "qingqian-browser": {
      "command": "node",
      "args": ["<青签安装目录或仓库>\\MCP\\server.mjs"]
    }
  }
}
```

各客户端的配置文件位置：

| 客户端 | 配置位置 |
|---|---|
| Trae | `C:\Users\<你>\AppData\Roaming\Trae CN\User\mcp.json` |
| Claude Desktop | `C:\Users\<你>\AppData\Roaming\Claude\claude_desktop_config.json` |
| Cursor / 其它 | 各自的 mcpServers 配置，格式相同 |

保存后重启客户端，工具列表里出现 `qingqian_targets / qingqian_cdp /
qingqian_events` 三个工具即安装成功。

## 四、不用安装的两条路

- **会自己写代码的 AI**（Trae 的智能体、豆包等）：不需要 MCP。把
  [`../内置浏览器智能体接管.md`](../内置浏览器智能体接管.md) 喂给它，
  它直接连 `127.0.0.1:9223` 说标准 CDP 协议，能力与 MCP 完全一致。
- **青签内部智能体**（答题助手、科研助手）：**默认已具备，无需任何安装**。
  它们走青签进程内通道（webctl），能力与本 MCP **完全对齐**（同样的任意
  CDP 透传 + 事件流 + 请求/响应环），另加语义层（ref 快照/点击/输入）与
  三级审批，且额外覆盖认证窗口等 9223 之外的 webview。

## 五、装好后怎么用（三个典型场景）

1. **看现在开着什么**：调 `qingqian_targets`。
2. **开页 + 等登录**：
   - `qingqian_cdp { method: "Target.createTarget", params: { url } }`
   - 若 url 是登录页，青签会**自动弹出可见登录标签**让用户手动登录；
     通知用户登录，然后轮询自己页面的 url 等回跳（会话自动可用）
3. **抓接口**（像 DevTools 的 Network 面板）：
   - 从 `qingqian_events` 里找 `Target.attachedToEvent` 拿 `sessionId`
   - `qingqian_cdp { method: "Network.enable", sessionId }`
   - `qingqian_cdp { method: "Page.navigate", params: { url }, sessionId }`
     （**先连上再导航**，加载期请求一个不丢）
   - `qingqian_events` 里读 `Network.requestWillBeSent` 流水
   - `qingqian_cdp { method: "Network.getResponseBody", params: { requestId }, sessionId }`
     读响应体

## 六、排错

| 现象 | 原因与处理 |
|---|---|
| `qingqian_targets` 报 9223 不可达 | 青签没运行 / 版本过旧 / AI 用了守护模式但进程刚被拉起还没就绪（等 2 秒重试） |
| 9223 有响应但 `/json/list` 为空 | 正常：还没有任何页面。`qingqian_cdp` 开一个即可 |
| 指令报「session 不存在」 | 页面被关闭或浏览器重启过，重新 attach（见接管文档 2.5/2 节） |
| 登录页弹出来但没自动弹 | 版本过旧；或该站点登录 URL 不含 sso/passport/login 特征——手动在青签里开登录页即可 |
| 端口被占 | 9223 被其它程序占用时标签环境开不出调试端口，释放端口重启青签 |

## 七、安全边界（必读）

调试端口只在本机回环开放，但**本机任何进程**都能连：连上即获得页面全部
数据（含已登录会话），且写能力全量开放。请只在本机信任环境使用；点击
提交/支付类按钮前，AI 应先向用户确认。
