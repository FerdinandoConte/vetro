; NSIS hooks for the Tauri installer (bundle.windows.nsis.installerHooks in installer/tauri.conf.json).
; The install is per-user (installMode currentUser): no administrator rights, everything under HKCU.
; The VDD driver in $INSTDIR\vdd is only copied; installing it needs admin and is a separate step
; (ADR-0017). Nothing here touches HKLM or a driver.

; The engine is a second exe that Tauri's own "is the app running" check does not know about. Same
; macro Tauri uses for Vetro.exe: matches the exact path of the exe (so only this install's engine),
; asks the user, and closes it through the Restart Manager. Without it its file stays locked.
; The tray goes first (Tauri asks for it only after this hook): it would start the engine again.
!macro NSIS_HOOK_PREINSTALL
  !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
  !insertmacro CheckIfAppIsRunning "$INSTDIR\vetro-engine.exe" "Vetro engine"
!macroend

; Autostart: the tray only. It starts the engine hidden when the engine's pipe is missing
; (apps/tray/src/app.rs), so no console window flashes at logon. The Run value is named after the
; product ("Vetro"): Tauri's uninstaller deletes HKCU\...\Run\Vetro itself (not on /UPDATE), so
; there is no PREUNINSTALL hook for it.
!macro NSIS_HOOK_POSTINSTALL
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}" '"$INSTDIR\${MAINBINARYNAME}.exe"'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
  !insertmacro CheckIfAppIsRunning "$INSTDIR\vetro-engine.exe" "Vetro engine"
!macroend

; "Delete the application data" ticked (and not an update): the engine keeps its private key and the
; paired tablets and the bitrate cap in %LOCALAPPDATA%\Vetro (not necessarily the install folder), and the user asked for
; them to go. virtual-monitor-on is the engine's note on how to put the screens back, and
; a .tmp is left only by an engine killed while it saved (paired.rs, `replace`; identity.rs,
; `create`). All are plain files; nothing else of the engine lives there.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    Delete "$LOCALAPPDATA\Vetro\identity.bin"
    Delete "$LOCALAPPDATA\Vetro\identity.bin.tmp"
    Delete "$LOCALAPPDATA\Vetro\paired.json"
    Delete "$LOCALAPPDATA\Vetro\paired.json.tmp"
    Delete "$LOCALAPPDATA\Vetro\settings.json"
    Delete "$LOCALAPPDATA\Vetro\settings.json.tmp"
    Delete "$LOCALAPPDATA\Vetro\virtual-monitor-on"
    Delete "$LOCALAPPDATA\Vetro\virtual-monitor-on.tmp"
    RMDir "$LOCALAPPDATA\Vetro"
  ${EndIf}
!macroend
