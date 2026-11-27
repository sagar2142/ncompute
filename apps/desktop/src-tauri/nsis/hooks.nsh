; Ncompute installer hooks (Tauri NSIS). The app installs per user, without administrator
; rights. Uninstalling removes what the app added: its agent, and the Ncompute engine (the
; WSL distro "ncompute-engine" holding job images). WSL itself stays installed.

!macro NSIS_HOOK_PREINSTALL
  ; Tauri has set the working directory to $INSTDIR. An agent left behind by an
  ; earlier desktop can lock either executable. Ask that exact agent to stop
  ; before copying anything, and wait for the host it manages to stop as well.
  IfFileExists "$INSTDIR\nc-agent.exe" nc_prepare_sidecars 0
  IfFileExists "$INSTDIR\nc-control-plane.exe" nc_prepare_sidecars nc_sidecars_ready
  nc_prepare_sidecars:
  StrCpy $0 "$SYSDIR\WindowsPowerShell\v1.0\powershell.exe"
  IfFileExists "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" 0 +2
    StrCpy $0 "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
  ; Keep each PowerShell command within NSIS's 1024-character string limit.
  nsExec::Exec /TIMEOUT=10000 `"$0" -NoProfile -NonInteractive -Command "$$ErrorActionPreference='Stop'; \
    $$agent=Get-Process nc-agent -EA SilentlyContinue | Where-Object Path -EQ (Join-Path (Get-Location) 'nc-agent.exe'); \
    if (!$$agent) { exit 0 }; \
    $$data=$$env:NC_AGENT_DATA_DIR; \
    if (!$$data) { $$data=Join-Path $$env:LOCALAPPDATA 'Ncompute\Ncompute\data\agent' }; \
    $$ep=Get-Content -LiteralPath (Join-Path $$data 'agent.json') -Raw | ConvertFrom-Json; \
    if (@($$agent).Count -ne 1 -or $$agent.Id -ne $$ep.pid) { exit 1 }; \
    $$request=[Net.HttpWebRequest]::Create(('http://127.0.0.1:{0}/v1/agent/shutdown' -f [int]$$ep.port)); \
    $$request.Method='POST'; $$request.ContentLength=0; $$request.Proxy=$$null; \
    $$request.Timeout=5000; $$request.AllowAutoRedirect=$$false; \
    $$request.Headers['Authorization']='Bearer '+$$ep.token; $$request.GetResponse().Dispose()"`
  Pop $1
  StrCmp $1 "0" 0 nc_sidecars_busy
  nsExec::Exec /TIMEOUT=50000 `"$0" -NoProfile -NonInteractive -Command "$$dir=Get-Location; \
    $$paths=(Join-Path $$dir 'nc-agent.exe'),(Join-Path $$dir 'nc-control-plane.exe'); \
    $$locked=Get-Process nc-agent,nc-control-plane -EA SilentlyContinue | Where-Object { $$_.Path -in $$paths }; \
    if ($$locked) { Wait-Process -InputObject $$locked -Timeout 45 -ErrorAction Stop }"`
  Pop $1
  StrCmp $1 "0" nc_sidecars_ready
  nc_sidecars_busy:
    MessageBox MB_ICONEXCLAMATION|MB_OK "Ncompute's background components could not close. Restart Windows, then run this installer again before opening Ncompute." /SD IDOK
    SetErrorLevel 1
    Abort
  nc_sidecars_ready:
!macroend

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
