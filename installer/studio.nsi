; Rust Virtual Camera Studio installer (NSIS 3). Build with scripts\build-release.ps1, or:
;   makensis /DVERSION=0.4.0 /DSRC=..\target\release /DOUT=..\dist\Setup.exe installer\studio.nsi
; Per-machine: Frame Server runs as LocalService and only loads COM classes from HKLM and
; DLLs it can read, so the camera source goes to Program Files and is registered in HKLM.

Unicode true
!include "MUI2.nsh"
!include "x64.nsh"

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef SRC
  !define SRC "..\target\release"
!endif
!ifndef OUT
  !define OUT "..\dist\RustVirtualCameraStudio-Setup-${VERSION}.exe"
!endif

!define APP "Rust Virtual Camera Studio"
!define EXE "VirtualCameraStudio.exe"
!define DLL "VirtualCameraSource.dll"
!define CLSID "{B2115BE6-510B-4E68-938E-0B086B79D8C8}"
!define CLSID_KEY "SOFTWARE\Classes\CLSID\${CLSID}"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\RustVirtualCamera"

Name "${APP}"
OutFile "${OUT}"
InstallDir "$PROGRAMFILES64\RustVirtualCamera"
RequestExecutionLevel admin
SetCompressor /SOLID lzma
!define MUI_ICON "..\assets\icon.ico"
!define MUI_UNICON "..\assets\icon.ico"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${APP}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "FileDescription" "${APP} installer"

!define MUI_FINISHPAGE_RUN "$INSTDIR\${EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "Start ${APP}"
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; The studio holds the camera DLL and its own exe open; ask the user to close it.
!macro WaitForStudioClosed
  !define /redef WAIT_ID ${__LINE__}
  retry_${WAIT_ID}:
    nsExec::ExecToStack 'cmd /c tasklist /FI "IMAGENAME eq ${EXE}" /NH | find /I "${EXE}"'
    Pop $0
    Pop $1
    StrCmp $0 "0" 0 done_${WAIT_ID}
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "${APP} is running. Exit it (tray icon > Exit), then click Retry." /SD IDCANCEL IDRETRY retry_${WAIT_ID}
      Abort
  done_${WAIT_ID}:
!macroend

; A DLL loaded by Frame Server cannot be overwritten or deleted, but it can be renamed:
; move it aside so the new file can be written; the old copy goes at the next reboot.
!macro MoveAsideIfLocked FILE
  IfFileExists "${FILE}" 0 +6
    ClearErrors
    Delete "${FILE}"
    IfErrors 0 +3
      Delete "${FILE}.old"
      Rename "${FILE}" "${FILE}.old"
    Delete /REBOOTOK "${FILE}.old"
!macroend

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "${APP} requires 64-bit Windows 11." /SD IDOK
    Abort
  ${EndIf}
  SetRegView 64
FunctionEnd

Section "Install"
  !insertmacro WaitForStudioClosed
  SetShellVarContext all
  SetOutPath "$INSTDIR"
  !insertmacro MoveAsideIfLocked "$INSTDIR\${DLL}"
  File "/oname=${EXE}" "${SRC}\VirtualCameraStudio.exe"
  File "/oname=${DLL}" "${SRC}\virtual_camera_source.dll"

  ; Same keys the DLL's DllRegisterServer writes.
  WriteRegStr HKLM "${CLSID_KEY}" "" "Rust Virtual Camera Source"
  WriteRegStr HKLM "${CLSID_KEY}\InprocServer32" "" "$INSTDIR\${DLL}"
  WriteRegStr HKLM "${CLSID_KEY}\InprocServer32" "ThreadingModel" "Both"

  ; Diagnostics log written by the camera source (LocalService) and the app (users).
  ; ($APPDATA is ProgramData in the all-users context.)
  CreateDirectory "$APPDATA\RustVirtualCamera"
  nsExec::Exec 'icacls "$APPDATA\RustVirtualCamera" /grant *S-1-5-19:(OI)(CI)M *S-1-5-32-545:(OI)(CI)M'

  CreateShortCut "$SMPROGRAMS\${APP}.lnk" "$INSTDIR\${EXE}"
  CreateShortCut "$DESKTOP\${APP}.lnk" "$INSTDIR\${EXE}"

  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKLM "${UNINST_KEY}" "DisplayName" "${APP}"
  WriteRegStr HKLM "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "${UNINST_KEY}" "Publisher" "Rust Virtual Camera Studio"
  WriteRegStr HKLM "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\${EXE}"
  WriteRegStr HKLM "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${UNINST_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKLM "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKLM "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINST_KEY}" "NoRepair" 1
SectionEnd

Function un.onInit
  SetRegView 64
FunctionEnd

Section "Uninstall"
  !insertmacro WaitForStudioClosed
  SetShellVarContext all
  DeleteRegKey HKLM "${CLSID_KEY}"
  !insertmacro MoveAsideIfLocked "$INSTDIR\${DLL}"
  Delete "$INSTDIR\${EXE}"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir /REBOOTOK "$INSTDIR"
  Delete "$SMPROGRAMS\${APP}.lnk"
  Delete "$DESKTOP\${APP}.lnk"
  RMDir /r "$APPDATA\RustVirtualCamera"
  DeleteRegKey HKLM "${UNINST_KEY}"

  ; Scenes and settings are the user's: keep them unless asked (silent uninstall keeps them).
  SetShellVarContext current
  IfFileExists "$APPDATA\RustVirtualCamera\profile.json" 0 +3
    MessageBox MB_YESNO|MB_ICONQUESTION "Also delete your scenes and settings ($APPDATA\RustVirtualCamera)?" /SD IDNO IDNO +2
    RMDir /r "$APPDATA\RustVirtualCamera"
SectionEnd
