; 青签 · NSIS 安装/卸载钩子
;
; 当前版本不再注册任何后台代理或开机任务；这里只负责清理旧版本可能遗留的
; 远控代理计划任务，避免升级后仍有一个指向已删除功能的常驻进程。
;
; 兼容旧安装：任务/标记不存在时命令会失败，忽略即可。

!macro QingqianRemoveLegacyRcTask
  nsExec::ExecToLog '"$SYSDIR\schtasks.exe" /End /TN QingqianRcAgent'
  Sleep 600
  nsExec::ExecToLog '"$SYSDIR\schtasks.exe" /Delete /TN QingqianRcAgent /F'
  Delete "$APPDATA\${BUNDLEID}\rc_agent_task.txt"
  Delete "$APPDATA\${BUNDLEID}\rc_agent_enabled.txt"
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro QingqianRemoveLegacyRcTask
  !if "${INSTALLMODE}" == "perMachine"
    SetShellVarContext all
  !endif
!macroend

; 注册浏览器接管环境变量（用户级）：
; AI 在任意终端读这个变量即可发现青签内置浏览器的 CDP 入口（标签环境 9223），
; 一台标准 Chromium 浏览器，全部走标准 DevTools 协议；协议见
; docs/内置浏览器智能体接管.md。写 HKCU\Environment 后广播
; WM_SETTINGCHANGE，让新开的终端立刻可见。
!macro QingqianRegisterBrowserEnv
  WriteRegStr HKCU "Environment" "QINGQIAN_CDP" "http://127.0.0.1:9223"
  ; 广播环境变量变更（HWND_BROADCAST, WM_SETTINGCHANGE, "Environment"）
  SendMessage 0xFFFF 0x001A 0 "Environment"
  DetailPrint "已注册环境变量 QINGQIAN_CDP（内置浏览器接管入口）"
!macroend

; 注册为系统级浏览器（与 Edge / 360 / 豆包等同级）：
; 按 Windows 的 RegisteredApplications + StartMenuInternet 约定写注册表，
; 之后「设置 → 应用 → 默认应用」里能看到「青签浏览器」，用户可把 http/https
; 交给它；其他应用点链接时以 `qingqian.exe <url>` 拉起（进程内把链接开进
; 内置浏览器，已有实例在跑则转发给它开标签）。
; 全部写 HKCU，不依赖安装模式与提权；Capabilities 让系统把它当浏览器识别。
!macro QingqianRegisterSystemBrowser
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\Qingqian" "" "青签浏览器"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\Qingqian\DefaultIcon" "" '"$INSTDIR\qingqian.exe,0"'
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\Qingqian\shell\open\command" "" '"$INSTDIR\qingqian.exe" "%1"'
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\Qingqian\Capabilities" "ApplicationName" "青签浏览器"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\Qingqian\Capabilities" "ApplicationIcon" '"$INSTDIR\qingqian.exe,0"'
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\Qingqian\Capabilities" "ApplicationDescription" "青签内置浏览器：多标签浏览，支持 AI 经 CDP 完全接管"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\Qingqian\Capabilities\StartMenu" "StartMenuInternet" "Qingqian"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\Qingqian\Capabilities\URLAssociations" "http" "QingqianURL"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\Qingqian\Capabilities\URLAssociations" "https" "QingqianURL"
  WriteRegStr HKCU "Software\RegisteredApplications" "青签浏览器" "Software\Clients\StartMenuInternet\Qingqian\Capabilities"
  ; ProgID：URL 关联真正指向的命令（与 StartMenuInternet 的 command 一致）
  WriteRegStr HKCU "Software\Classes\QingqianURL" "" "URL:青签浏览器"
  WriteRegStr HKCU "Software\Classes\QingqianURL" "URL Protocol" ""
  WriteRegStr HKCU "Software\Classes\QingqianURL\shell\open\command" "" '"$INSTDIR\qingqian.exe" "%1"'
  DetailPrint "已注册系统浏览器（青签浏览器，可在 Windows 默认应用中选择）"
!macroend

!macro NSIS_HOOK_POSTINSTALL
  !insertmacro QingqianRegisterBrowserEnv
  !insertmacro QingqianRegisterSystemBrowser
  ; MCP 文件夹在仓库根（src-tauri 之外），打包后落在 _up_/MCP：挪到安装根
  IfFileExists "$INSTDIR\_up_\MCP\server.mjs" 0 qingqian_mcp_done
    Rename "$INSTDIR\_up_\MCP" "$INSTDIR\MCP"
    RMDir "$INSTDIR\_up_"
  qingqian_mcp_done:
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro QingqianRemoveLegacyRcTask
  ; 环境变量随卸载清理（安装时注册的浏览器接管入口）
  DeleteRegValue HKCU "Environment" "QINGQIAN_CDP"
  DeleteRegValue HKCU "Environment" "QINGQIAN_CTRL"
  SendMessage 0xFFFF 0x001A 0 "Environment"
  ; 系统浏览器注册随卸载清理
  DeleteRegKey HKCU "Software\Clients\StartMenuInternet\Qingqian"
  DeleteRegValue HKCU "Software\RegisteredApplications" "青签浏览器"
  DeleteRegKey /ifempty HKCU "Software\Classes\QingqianURL"
  !if "${INSTALLMODE}" == "perMachine"
    SetShellVarContext all
  !endif

  ; 科研助手的热安装模块（Lean 4 等第三方工具链，$INSTDIR\mod\）：
  ; 与「删除本机用户文件」复选项并列的卸载询问——勾选删除用户数据只清 appdata，
  ; 这里的询问决定是否连 mod 目录一起删（不删则重装后可继续使用，无需重新下载）。
  ${If} ${FileExists} "$INSTDIR\mod\*.*"
    MessageBox MB_YESNO|MB_ICONQUESTION \
      "是否同时删除本软件下载的第三方模块（mod 文件夹，含 Lean 4 工具链，约 300MB）？$\n$\n选择「是」随卸载一起删除；选择「否」保留，重装后可继续使用。" \
      IDYES QingqianDelModules
    Goto QingqianKeepModules
    QingqianDelModules:
      RMDir /r "$INSTDIR\mod"
      DetailPrint "已删除第三方模块目录（mod）"
    QingqianKeepModules:
  ${EndIf}
!macroend
