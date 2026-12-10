; SOVERA Windows installer (NSIS) — per-user, no admin required.
;
; Built by the `installer` job in .github/workflows/release.yml with:
;   makensis -DSTAGING_DIR=<dir with sovera.exe + sovera-extwasm.exe + sovera-gui.exe> \
;            -DVERSION=<release version> -DVI_VERSION=<x.y.z.0> \
;            packaging/windows/sovera.nsi
; Output: Sovera-Setup.exe next to this script's working directory.
;
; Silent install is supported natively by NSIS: run with /S.
; Uninstall: entry in "Apps & features" (HKCU, per-user) or
;   $INSTDIR\uninstall.exe [/S for silent uninstall].

Unicode true
RequestExecutionLevel user

Function .onInit
  SetShellVarContext current
FunctionEnd

!ifndef VERSION
  !define VERSION "0.1.0"
!endif
!ifndef VI_VERSION
  !define VI_VERSION "0.1.0.0"
!endif
!ifndef PRODUCT_NAME
  !define PRODUCT_NAME "SOVERA"
!endif
!ifndef STAGING_DIR
  !define STAGING_DIR "staging"
!endif

Name "${PRODUCT_NAME} ${VERSION}"
OutFile "Sovera-Setup.exe"
InstallDir "$LOCALAPPDATA\Programs\SOVERA"
InstallDirRegKey HKCU "Software\SOVERA" "InstallDir"

VIProductVersion "${VI_VERSION}"
VIAddVersionKey "ProductName" "${PRODUCT_NAME}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileDescription" "SOVERA installer"
VIAddVersionKey "CompanyName" "SOVERA contributors"
VIAddVersionKey "LegalCopyright" "GPL-3.0-or-later"
VIAddVersionKey "FileVersion" "${VI_VERSION}"

; Brand icon (committed at packaging/brand/sovera.ico). The path is relative
; to this script's directory (packaging/windows/), so it resolves no matter
; whether makensis is invoked from the repo root (release.yml installer job,
; ci.yml packaging NSIS smoke) or from packaging/windows/.
!define MUI_ICON "..\brand\sovera.ico"
!define MUI_UNICON "..\brand\sovera.ico"

!include "MUI2.nsh"

!define MUI_ABORTWARNING
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Section "SOVERA" SecMain
  SetOutPath "$INSTDIR"
  File "${STAGING_DIR}\sovera.exe"
  File "${STAGING_DIR}\sovera-extwasm.exe"
  File "${STAGING_DIR}\sovera-gui.exe"

  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateDirectory "$SMPROGRAMS\SOVERA"
  CreateShortcut "$SMPROGRAMS\SOVERA\SOVERA.lnk" "$INSTDIR\sovera.exe"
  CreateShortcut "$SMPROGRAMS\SOVERA\SOVERA GUI.lnk" "$INSTDIR\sovera-gui.exe"

  WriteRegStr HKCU "Software\SOVERA" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\SOVERA" "Version" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\SOVERA" "DisplayName" "${PRODUCT_NAME} ${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\SOVERA" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\SOVERA" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\SOVERA" "Publisher" "SOVERA contributors"
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\SOVERA" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\SOVERA" "NoRepair" 1
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\sovera.exe"
  Delete "$INSTDIR\sovera-extwasm.exe"
  Delete "$INSTDIR\sovera-gui.exe"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\SOVERA\SOVERA.lnk"
  Delete "$SMPROGRAMS\SOVERA\SOVERA GUI.lnk"
  RMDir "$SMPROGRAMS\SOVERA"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\SOVERA"
  DeleteRegKey HKCU "Software\SOVERA"
SectionEnd
