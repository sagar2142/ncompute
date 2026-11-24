; Ncompute installer hooks (Tauri NSIS). The app installs per user, without administrator
; rights. Uninstalling removes what the app added: its agent, and the Ncompute engine (the
; WSL distro "ncompute-engine" holding job images). WSL itself stays installed.

!macro NSIS_HOOK_PREUNINSTALL
  ; Stop this installation's agent if it is still running.
  nsExec::Exec 'powershell.exe -NoProfile -NonInteractive -Command "Get-Process nc-agent -ErrorAction SilentlyContinue | Where-Object { $$_.Path -like ''$INSTDIR\*'' } | Stop-Process -Force"'
  ; Remove the engine (64-bit wsl.exe; this installer may run as a 32-bit process).
  StrCpy $0 "$SYSDIR\wsl.exe"
  IfFileExists "$WINDIR\Sysnative\wsl.exe" 0 nc_wsl_path_done
    StrCpy $0 "$WINDIR\Sysnative\wsl.exe"
  nc_wsl_path_done:
  IfFileExists "$0" 0 nc_wsl_done
    nsExec::Exec '"$0" --unregister ncompute-engine'
  nc_wsl_done:
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; "Delete the application data" also removes the agent's data: device key, settings,
  ; checkpoint store, logs.
  ${If} $DeleteAppDataCheckboxState = 1
    RMDir /r "$LOCALAPPDATA\Ncompute\Ncompute"
  ${EndIf}
!macroend
