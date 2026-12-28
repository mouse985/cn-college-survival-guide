# 青签模块切割交接

在基线 `7236fe4` 之后分两次停用了校园撰写、桌面首页的系统定位、禁网工具。页面、模块实现、字库和用户数据仍保留。下一步由用户手动编译、运行验收，再决定是否删除。

## 当前状态

- 校园撰写在 Windows 和 Android 均停用。应用不再依赖 `xiaoyuan` 和 MuPDF，不注册 7 条手写命令、手写插件或对应权益展示项，不再打包手写资源。原 Tauri 资源列表存放在 `src-tauri/xiaoyuan/bundle-resources.json`。
- 桌面“系统定位”页、2 条探测命令、命令行辅助入口、状态注册和退出清理均已停用。签到、地图、浏览器定位、校园跑和 Android 定位的业务代码未动。
- 禁网工具已断开首页、导航、前端公共接口、全局样式、Rust 模块、9 条命令、错误类型与诊断码。禁网与桌面系统定位共用的权限查询模块同步停用。Windows 防火墙和进程快照功能不再启用，窗口库仍使用注册表，面试助手仍使用线程功能。
- 旧版已写入 Windows 的防火墙规则可能继续生效。此次没有查询或修改系统规则，也没有改动本地 `netblock.json`。如需使用原工具管理规则，请保留旧版程序。
- 默认 TypeScript 检查跳过三个页面和三个专用接口，Vite 没有导入这些文件。Android 编译任务排除手写插件源码。开发版 Rust 恢复增量编译，发布版配置未改。

## 改动位置

| 文件 | 变更 |
|---|---|
| `src/App.tsx`、`src/views/PlatformPicker.tsx` | 停用页面导入、路由、回退判断、回调和卡片 |
| `src/api.ts`、`src/types.ts`、`src/views/{SystemLocation,XiaoyuanWrite}.tsx` | 两个页面改从自己的接口文件导入，公共接口不再导出这些命令 |
| `src/views/systemLocationApi.ts`、`src/views/xiaoyuanApi.ts` | 原样收纳两组专用接口和类型 |
| `src-tauri/src/{main,lib,entitlement,paths}.rs` | 停用模块接线、辅助入口、命令、权益展示和专用缓存函数 |
| `src/views/{NetBlock.tsx,netblockApi.ts,netblock.css}`、`src/styles.css` | 将禁网类型、调用与专用样式移到页面旁，仅禁网页导入 |
| `tsconfig.json` | 排除三个停用页面和三个接口文件 |
| `src-tauri/src/{netblock,windows_privilege,system_location}.rs` | 先将权限判断独立，现三个模块均不接入主程序 |
| `src-tauri/src/{lib,error,diag_codes}.rs` | 保留禁网接线和错误定义的注释，诊断编号 29 留空 |
| `src-tauri/Cargo.toml`、`src-tauri/Cargo.lock` | 断开手写依赖，停用系统定位专属 Windows 功能，更新依赖锁 |
| `src-tauri/tauri.conf.json`、`src-tauri/tauri.windows.conf.json`、`src-tauri/xiaoyuan/bundle-resources.json` | 移存原资源清单，保留其余打包资源 |
| `src-tauri/gen/android/app/build.gradle.kts` | 停用手写字库压缩和 APK 资源接入，排除 `XiaoyuanPlugin.kt` |

## 验证结果

- 默认 TypeScript 检查通过，6 个停用文件未参与。另行检查这 6 个文件也通过。Vite 生产构建检查了 1,824 个模块，三个页面、专用接口和样式均未进入产物。模拟 Windows 和 Android 首页渲染通过，学习通和人才呀卡片点击回调正确。
- 两次切割后 Rust 命令从 231 条降至 222 条，再降至 213 条。本次前后端均仅减少禁网的 9 条调用，其余比对项顺序一致。禁网页面主体、类型、调用、样式、后端实现和权限辅助代码均已与本次改动前比对。
- Windows 和 Android ARM64 发布功能的锁定依赖树均通过离线检查，无手写引擎或 MuPDF，仍含定位插件。Rust 改动文件通过语法解析，已核对资源清单。未编译运行完整应用、生成安装包或测量整包耗时。
- 使用 Gradle 9.6.1 和 Kotlin 2.2.10 独立验证了项目的排除规则。32 个 Kotlin 源文件中仅排除 `XiaoyuanPlugin.kt`，保留 31 个。当前缺少 `src-tauri/gen/android/keystore.properties`，项目的签名配置会在配置阶段检查该文件，尚未执行 Android 整包验证。
- `git diff --check` 通过。

## 人工验收

1. 按原方式编译并启动桌面应用。确认首页没有“校园撰写”“系统定位”和“禁网工具”，其他卡片、返回导航、托盘和正常退出仍可用。
2. 检查首页“平台入口”的学习通和人才呀博思 2.0，确认能分别进入对应的账号页并返回。
3. 查看原有账号、课程、签到页和地图，打开内置浏览器、科研助手、终端、包管理及其他常用功能。
4. 如需验收 Android，检查首页没有手写入口，原生定位、地图、文件选择和返回导航仍可用。
5. 验收通过后再决定是否手动删除下列独立文件。旧安装目录或构建缓存中可能仍有此前的字库副本，检查新安装包时请区分来源。

## 后续可手动删除的独立文件

以下内容仍保留在工作区。只在完成验收后处理，公共文件只清理已停用的注释段。

| 模块 | 专有文件或目录 |
|---|---|
| 手写前端 | `src/views/XiaoyuanWrite.tsx`、`src/views/xiaoyuanApi.ts`、`src/views/xiaoyuan.css` |
| 手写后端 | `src-tauri/src/cmd_xiaoyuan.rs`、`src-tauri/src/xiaoyuan_android.rs`、`src-tauri/xiaoyuan/` |
| 手写 Android 插件 | `src-tauri/gen/android/app/src/main/java/com/qingqian/app/XiaoyuanPlugin.kt` |
| 手写字库 | `src-tauri/data/xiaoyuan/`，含原始运行资产，请先确认有可恢复的副本 |
| 桌面系统定位 | `src/views/SystemLocation.tsx`、`src/views/systemLocationApi.ts`、`src-tauri/src/system_location.rs` |
| 禁网工具 | `src/views/NetBlock.tsx`、`src/views/netblockApi.ts`、`src/views/netblock.css`、`src-tauri/src/netblock.rs` |
| 禁网和桌面系统定位共用 | `src-tauri/src/windows_privilege.rs`，两个模块都确认不再保留时再处理 |

**需要保留** `src-tauri/src/cmd_location.rs`、`src-tauri/plugins/mock-location/`、通用 Android 文件桥、Python 运行时及科研文档模块。勿整文件删除公共接线、类型、配置或依赖锁文件。

若要恢复禁网，重新接入页面、路由、卡片、Rust 模块与命令、错误类型及诊断码，恢复对应 Windows 依赖功能，并移除该页面和接口在 `tsconfig.json` 中的排除项。恢复手写模块时还需撤销 Kotlin 排除规则，重新接入手写资源，并按 `Cargo.toml` 的说明检查 MuPDF 和增量编译的兼容性。
