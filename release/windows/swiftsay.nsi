Unicode True
!include "MUI2.nsh"
!include "x64.nsh"

!ifndef EXECUTABLE
  !define EXECUTABLE "target\release\swiftsay.exe"
!endif
!ifndef OUTPUT
  !define OUTPUT "release\dist\SwiftSay-Setup-x64.exe"
!endif

!ifndef ICON
  !define ICON "release\windows\swiftsay.ico"
!endif

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"

Name "SwiftSay"
OutFile "${OUTPUT}"
RequestExecutionLevel user
InstallDir "$LOCALAPPDATA\Programs\SwiftSay"
InstallDirRegKey HKCU "Software\SwiftSay" "InstallDir"
ShowInstDetails show

!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "SwiftSay requires 64-bit Windows."
    Abort
  ${EndIf}
FunctionEnd

Section "SwiftSay"
  SetShellVarContext current
  SetOutPath "$INSTDIR"
  File /oname=swiftsay.exe "${EXECUTABLE}"
  File /oname=swiftsay.ico "${ICON}"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateDirectory "$SMPROGRAMS\SwiftSay"
  CreateShortcut "$SMPROGRAMS\SwiftSay\SwiftSay.lnk" "$INSTDIR\swiftsay.exe" "" "$INSTDIR\swiftsay.ico" 0
  WriteRegStr HKCU "Software\SwiftSay" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\SwiftSay" "DisplayName" "SwiftSay"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\SwiftSay" "DisplayVersion" "0.1.1"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\SwiftSay" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\SwiftSay" "DisplayIcon" "$INSTDIR\swiftsay.ico"
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\SwiftSay" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\SwiftSay" "NoRepair" 1
SectionEnd

Section "Uninstall"
  SetShellVarContext current
  Delete "$SMPROGRAMS\SwiftSay\SwiftSay.lnk"
  RMDir "$SMPROGRAMS\SwiftSay"
  Delete "$INSTDIR\swiftsay.exe"
  Delete "$INSTDIR\swiftsay.ico"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\SwiftSay"
  DeleteRegKey HKCU "Software\SwiftSay"
SectionEnd
