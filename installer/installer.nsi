!include "MUI2.nsh"

!ifndef VERSION
  !define VERSION "1.0.0"
!endif

!define APP_NAME "Windows Audio Switcher"
!define EXE_NAME "Windows Audio Switcher.exe"
!define PUBLISHER "nerhZ"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_NAME}"
!define TRAY_WND_CLASS "WindowsAudioSwitcherTrayWnd"

Name "${APP_NAME} ${VERSION}"
OutFile "..\dist-installer\Windows-Audio-Switcher_${VERSION}_x64-setup.exe"
InstallDir "$LOCALAPPDATA\${APP_NAME}"
RequestExecutionLevel user
Unicode True
SetCompressor /SOLID lzma

!define MUI_ICON "..\icons\icon.ico"
!define MUI_UNICON "..\icons\icon.ico"
!define MUI_ABORTWARNING

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

; Cleanly stop any running instance before replacing or deleting the binary.
; Sends WM_CLOSE to the native tray window first, then falls back to taskkill
; (also handles upgrading from older Tauri builds).
!macro StopRunningApp
  FindWindow $0 "${TRAY_WND_CLASS}" ""
  StrCmp $0 0 +3
    SendMessage $0 0x0010 0 0
    Sleep 300
  nsExec::ExecToLog 'taskkill /F /IM "${EXE_NAME}"'
  Sleep 200
!macroend

Section "Install"
  !insertmacro StopRunningApp

  SetOutPath "$INSTDIR"
  File "/oname=${EXE_NAME}" "..\target\release\windows-audio-switcher.exe"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  ; Start Menu shortcut
  CreateShortcut "$SMPROGRAMS\${APP_NAME}.lnk" "$INSTDIR\${EXE_NAME}" "" "$INSTDIR\${EXE_NAME}" 0

  ; Add/Remove Programs (per-user HKCU)
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "${PUBLISHER}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\${EXE_NAME},0"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1

  ; Launch immediately (covers both interactive install and silent /S auto-updates)
  Exec '"$INSTDIR\${EXE_NAME}"'
SectionEnd

Section "Uninstall"
  !insertmacro StopRunningApp

  ; Clean up autostart Scheduled Task and any legacy HKCU\Run entries
  nsExec::ExecToLog 'schtasks /Delete /TN "${APP_NAME}" /F'
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${APP_NAME}"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "${APP_NAME}"

  Delete "$SMPROGRAMS\${APP_NAME}.lnk"
  Delete "$INSTDIR\${EXE_NAME}"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  DeleteRegKey HKCU "${UNINSTALL_KEY}"
SectionEnd
