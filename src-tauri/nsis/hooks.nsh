!macro QingqianRemoveLegacyRcTask
  Push $R9
  nsExec::ExecToLog '"$SYSDIR\schtasks.exe" /End /TN QingqianRcAgent'
  Pop $R9
  Sleep 600
  nsExec::ExecToLog '"$SYSDIR\schtasks.exe" /Delete /TN QingqianRcAgent /F'
  Pop $R9
  Delete "$APPDATA\${BUNDLEID}\rc_agent_task.txt"
  Delete "$APPDATA\${BUNDLEID}\rc_agent_enabled.txt"
  Pop $R9
!macroend

!macro QingqianKillInstDirProcesses
  Push $R9
  System::Call 'kernel32::SetEnvironmentVariable(t "QINGQIAN_INSTDIR", t "$INSTDIR")'
  nsExec::ExecToLog 'powershell -NoProfile -ExecutionPolicy Bypass -Command "$$d=$$env:QINGQIAN_INSTDIR+[char]92; $$p=(Get-CimInstance Win32_Process | Where-Object { $$_.ProcessId -eq $$PID }).ParentProcessId; Get-CimInstance Win32_Process | Where-Object { $$_.ProcessId -ne $$PID -and $$_.ProcessId -ne $$p -and $$_.ExecutablePath -and $$_.ExecutablePath.StartsWith($$d,[System.StringComparison]::OrdinalIgnoreCase) } | ForEach-Object { Stop-Process -Id $$_.ProcessId -Force -ErrorAction SilentlyContinue }"'
  Pop $R9
  System::Call 'kernel32::SetEnvironmentVariable(t "QINGQIAN_INSTDIR", p 0)'
  Pop $R9
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro QingqianRemoveLegacyRcTask
  !insertmacro QingqianKillInstDirProcesses
  Push $R8
  StrCpy $R8 0
  qq_clear_uninstaller:
    Delete "$INSTDIR\uninstall.exe"
    IfFileExists "$INSTDIR\uninstall.exe" 0 qq_clear_uninstaller_done
    IntOp $R8 $R8 + 1
    IntCmp $R8 10 qq_clear_uninstaller_done
    Sleep 200
    Goto qq_clear_uninstaller
  qq_clear_uninstaller_done:
  Pop $R8
  !if "${INSTALLMODE}" == "perMachine"
    SetShellVarContext all
  !endif
!macroend

!macro QingqianRegisterBrowserEnv
  WriteRegStr HKCU "Environment" "QINGQIAN_CDP" "http://127.0.0.1:9223"
  SendMessage 0xFFFF 0x001A 0 "Environment" /TIMEOUT=2000
  DetailPrint "已注册环境变量 QINGQIAN_CDP（内置浏览器接管入口）"
!macroend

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
  WriteRegStr HKCU "Software\Classes\QingqianURL" "" "URL:青签浏览器"
  WriteRegStr HKCU "Software\Classes\QingqianURL" "URL Protocol" ""
  WriteRegStr HKCU "Software\Classes\QingqianURL\shell\open\command" "" '"$INSTDIR\qingqian.exe" "%1"'
  DetailPrint "已注册系统浏览器（青签浏览器，可在 Windows 默认应用中选择）"
!macroend

!macro NSIS_HOOK_POSTINSTALL
  !insertmacro QingqianRegisterBrowserEnv
  !insertmacro QingqianRegisterSystemBrowser
  IfFileExists "$INSTDIR\_up_\MCP\server.mjs" 0 qingqian_mcp_done
    Rename "$INSTDIR\_up_\MCP" "$INSTDIR\MCP"
    RMDir "$INSTDIR\_up_"
  qingqian_mcp_done:
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro QingqianKillInstDirProcesses
  !insertmacro QingqianRemoveLegacyRcTask
  DeleteRegValue HKCU "Environment" "QINGQIAN_CDP"
  DeleteRegValue HKCU "Environment" "QINGQIAN_CTRL"
  SendMessage 0xFFFF 0x001A 0 "Environment" /TIMEOUT=2000
  DeleteRegKey HKCU "Software\Clients\StartMenuInternet\Qingqian"
  DeleteRegValue HKCU "Software\RegisteredApplications" "青签浏览器"
  DeleteRegKey /ifempty HKCU "Software\Classes\QingqianURL"
  !if "${INSTALLMODE}" == "perMachine"
    SetShellVarContext all
  !endif

  Push $R6
  Push $R7
  StrCpy $R7 0
  ${GetOptions} $CMDLINE "_?=" $R6
  ${IfNot} ${Errors}
    StrCpy $R7 1
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\mod\*.*"
    IfSilent qingqian_keep_modules
    ${If} $R7 = 1
    ${OrIf} $PassiveMode = 1
    ${OrIf} $UpdateMode = 1
      Goto qingqian_keep_modules
    ${EndIf}
    MessageBox MB_YESNO|MB_ICONQUESTION \
      "是否同时删除本软件下载的第三方模块（mod 文件夹，含 Lean 4 工具链，约 300MB）？$\n$\n选择「是」随卸载一起删除；选择「否」保留，重装后可继续使用。" \
      IDYES QingqianDelModules
    Goto qingqian_keep_modules
    QingqianDelModules:
      RMDir /r "$INSTDIR\mod"
      DetailPrint "已删除第三方模块目录（mod）"
  ${EndIf}
  qingqian_keep_modules:
  Pop $R7
  Pop $R6
!macroend
