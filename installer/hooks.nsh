; NSIS hooks for the Tauri installer (bundle.windows.nsis.installerHooks in apps/tray/tauri.conf.json).
; The install is per-user (installMode currentUser): no administrator rights, everything under HKCU.
; The VDD driver in $INSTDIR\vdd is only copied; installing it needs admin and is a separate step
; (ADR-0017). Nothing here touches HKLM or a driver.

; The engine is a second exe that Tauri's own "is the app running" check does not know about: stop
; it, or its file stays locked on update and uninstall. Our own processes only: taskkill cannot end
; another user's.
!macro VETRO_STOP_ENGINE
  nsExec::Exec 'taskkill /F /IM vetro-engine.exe'
  Pop $0
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro VETRO_STOP_ENGINE
!macroend

; Autostart: the tray only. It starts the engine hidden when the engine's pipe is missing
; (apps/tray/src/app.rs), so no console window flashes at logon.
!macro NSIS_HOOK_POSTINSTALL
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Vetro" '"$INSTDIR\${MAINBINARYNAME}.exe"'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Vetro"
  !insertmacro VETRO_STOP_ENGINE
!macroend
