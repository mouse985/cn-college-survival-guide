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

!macro NSIS_HOOK_POSTINSTALL
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro QingqianRemoveLegacyRcTask
  !if "${INSTALLMODE}" == "perMachine"
    SetShellVarContext all
  !endif
!macroend
