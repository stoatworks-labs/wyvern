; Wyvern for Windows: installs wyvern.exe (the tray program) for the current user, with
; a Start menu entry, an optional start at sign-in, and an uninstaller.
;
;   makensis -DVERSION=0.3.0 -DEXE=path\to\wyvern.exe -DICON=wyvern.ico -DOUT=Wyvern-0.3.0-windows-setup.exe wyvern.nsi
Unicode true
!include "MUI2.nsh"
Name "Wyvern ${VERSION}"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\Wyvern"
RequestExecutionLevel user
SetCompressor /SOLID lzma
!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_FINISHPAGE_RUN "$INSTDIR\wyvern.exe"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Section "Wyvern" main
  SectionIn RO
  SetOutPath "$INSTDIR"
  File "/oname=wyvern.exe" "${EXE}"
  File "/oname=wyvern.ico" "${ICON}"
  WriteUninstaller "$INSTDIR\Uninstall Wyvern.exe"
  CreateShortcut "$SMPROGRAMS\Wyvern.lnk" "$INSTDIR\wyvern.exe" "" "$INSTDIR\wyvern.ico"
  !define KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Wyvern"
  WriteRegStr HKCU "${KEY}" "DisplayName" "Wyvern"
  WriteRegStr HKCU "${KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${KEY}" "Publisher" "Stoatworks Labs"
  WriteRegStr HKCU "${KEY}" "DisplayIcon" "$INSTDIR\wyvern.ico"
  WriteRegStr HKCU "${KEY}" "UninstallString" '"$INSTDIR\Uninstall Wyvern.exe"'
  WriteRegDWORD HKCU "${KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${KEY}" "NoRepair" 1
SectionEnd

Section "Start Wyvern when I sign in" startup
  CreateShortcut "$SMSTARTUP\Wyvern.lnk" "$INSTDIR\wyvern.exe" "" "$INSTDIR\wyvern.ico"
SectionEnd

; Wyvern's own data (its database, in %APPDATA%\wyvern) is left where it is.
Section "Uninstall"
  Delete "$INSTDIR\wyvern.exe"
  Delete "$INSTDIR\wyvern.ico"
  Delete "$INSTDIR\Uninstall Wyvern.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Wyvern.lnk"
  Delete "$SMSTARTUP\Wyvern.lnk"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Wyvern"
SectionEnd
