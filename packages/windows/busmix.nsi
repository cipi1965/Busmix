; Busmix-<version>-setup.exe, made by package-windows.sh. /S installs without asking anything. With /UPDATE, as Busmix
; starts it, it waits for Busmix to end, shows only how far it is, and opens Busmix again.
Unicode true
SetCompressor /SOLID lzma
!include MUI2.nsh
!include x64.nsh
!include WinVer.nsh
!include LogicLib.nsh
!include FileFunc.nsh

Name "Busmix"
OutFile "${OUT}"
InstallDir "$PROGRAMFILES64\Busmix"
RequestExecutionLevel admin
!define ENTRY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Busmix"
!define ASIO "Software\Classes\CLSID\{5C0BE0CF-7D0E-4A8C-9B5E-6B1F3A92D417}\InprocServer32"
; usbip-win2 runs the virtual devices. Its own installer comes along unchanged, and adds its own entry for removing it
!ifndef USBIP_PLACE
    !define USBIP_PLACE "$PROGRAMFILES64\USBip\usbip.exe"
!endif
Var Update
VIProductVersion "${VERSION}.0"
VIAddVersionKey ProductName "Busmix"
VIAddVersionKey FileDescription "Busmix setup"
VIAddVersionKey FileVersion "${VERSION}"
VIAddVersionKey ProductVersion "${VERSION}"
VIAddVersionKey LegalCopyright "GPL-3.0"

!define MUI_ICON "${FILES}/busmix.ico"
!define MUI_UNICON "${FILES}/busmix.ico"
!define MUI_ABORTWARNING
!define MUI_COMPONENTSPAGE_SMALLDESC
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION Open
!define MUI_FINISHPAGE_RUN_TEXT "Open Busmix"
!define MUI_PAGE_CUSTOMFUNCTION_PRE NotInUpdate
!insertmacro MUI_PAGE_COMPONENTS
!define MUI_PAGE_CUSTOMFUNCTION_PRE NotInUpdate
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_PAGE_CUSTOMFUNCTION_PRE NotInUpdate
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; signs the uninstaller too, while this is made
!uninstfinalize '${SIGN} "%1"' = 0

; as the user, not as administrator
Function Open
    Exec '"$WINDIR\explorer.exe" "$SMPROGRAMS\Busmix.lnk"'
FunctionEnd

Function NotInUpdate
    ${If} $Update == 1
        Abort
    ${EndIf}
FunctionEnd

Function .onInstSuccess
    ${If} $Update == 1
        Call Open
    ${EndIf}
FunctionEnd

Section "Busmix"
    SectionIn RO
    ${If} $Update == 1
        SetAutoClose true
    ${EndIf}
    Call Free
    SetOutPath $INSTDIR
    File "${FILES}/busmix-ui.exe"
    File "${FILES}/busmix.exe"
    File "${FILES}/busmix-plugins.exe"
    File "${FILES}/busmix_asio.dll"
    File "${FILES}/WinSparkle.dll"
    File "${FILES}/LICENSE.txt"
    File "${FILES}/Libraries.txt"
    File "${FILES}/usbip-win2-LICENSE.txt"
    WriteUninstaller "$INSTDIR\uninstall.exe"
    CreateShortcut "$SMPROGRAMS\Busmix.lnk" "$INSTDIR\busmix-ui.exe"
    WriteRegStr HKLM "${ENTRY}" "DisplayName" "Busmix"
    WriteRegStr HKLM "${ENTRY}" "DisplayVersion" "${VERSION}"
    WriteRegStr HKLM "${ENTRY}" "DisplayIcon" "$INSTDIR\busmix-ui.exe"
    WriteRegStr HKLM "${ENTRY}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKLM "${ENTRY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
    WriteRegStr HKLM "${ENTRY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
    WriteRegDWORD HKLM "${ENTRY}" "NoModify" 1
    WriteRegDWORD HKLM "${ENTRY}" "NoRepair" 1
    SectionGetSize 0 $0
    WriteRegDWORD HKLM "${ENTRY}" "EstimatedSize" $0

    ${DisableX64FSRedirection}
    ExecWait '"$SYSDIR\regsvr32.exe" /s "$INSTDIR\busmix_asio.dll"' $0
    ${EnableX64FSRedirection}
    ${If} $0 != 0
        MessageBox MB_ICONEXCLAMATION "Busmix can't be added as an ASIO device for music programs ($0). All the rest works." /SD IDOK
    ${EndIf}
SectionEnd

Section "Virtual inputs and outputs" VIRTUAL
    InitPluginsDir
    SetOutPath $PLUGINSDIR
    File "/oname=usbip-setup.exe" "${USBIP_SETUP}"
    DetailPrint "Installing usbip-win2 ${USBIP_VERSION}..."
    ExecWait '"$PLUGINSDIR\usbip-setup.exe" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /COMPONENTS="main,client" /TASKS="vcredist"' $0
    SetOutPath $INSTDIR
    ${If} $0 == 0
        SetRebootFlag true
    ${Else}
        MessageBox MB_ICONEXCLAMATION "usbip-win2 can't be installed ($0). Busmix works, but without virtual inputs and outputs." /SD IDOK
    ${EndIf}
SectionEnd

!macro Prepare un init
Function ${init}
    ${IfNot} ${IsNativeAMD64}
        MessageBox MB_ICONSTOP "Busmix needs 64-bit Windows on an Intel or AMD processor." /SD IDOK
        SetErrorLevel 2
        Quit
    ${EndIf}
    SetRegView 64
    SetShellVarContext all
    !if "${un}" == ""
        ${IfNot} ${AtLeastBuild} 19041
            MessageBox MB_ICONSTOP "Busmix needs Windows 10 version 2004 or later." /SD IDOK
            SetErrorLevel 2
            Quit
        ${EndIf}
        ReadRegStr $0 HKLM "${ENTRY}" "InstallLocation"
        ${If} $0 != ""
        ${AndIf} $INSTDIR == "$PROGRAMFILES64\Busmix"
            StrCpy $INSTDIR $0
        ${EndIf}
        ; one that's there stays as it is: other programs may use it too
        ${If} ${FileExists} "${USBIP_PLACE}"
            !insertmacro UnselectSection ${VIRTUAL}
            !insertmacro SetSectionFlag ${VIRTUAL} ${SF_RO}
            SectionSetText ${VIRTUAL} "Virtual inputs and outputs (already there)"
        ${EndIf}
        ${GetParameters} $0
        ClearErrors
        ${GetOptions} $0 "/UPDATE" $1
        ${IfNot} ${Errors}
            StrCpy $Update 1
            ; whoever has Busmix without them wanted it so
            !insertmacro UnselectSection ${VIRTUAL}
        ${EndIf}
    !endif
FunctionEnd

; Windows doesn't replace files that a program has open
Function ${un}Free
    StrCpy $3 0
    ${For} $1 1 4
        ${Select} $1
            ${Case} 1
                StrCpy $0 "busmix-ui.exe"
            ${Case} 2
                StrCpy $0 "busmix.exe"
            ${Case} 3
                StrCpy $0 "busmix-plugins.exe"
            ${Case} 4
                StrCpy $0 "busmix_asio.dll"
        ${EndSelect}
        ${While} ${FileExists} "$INSTDIR\$0"
            ClearErrors
            FileOpen $2 "$INSTDIR\$0" a
            ${IfNot} ${Errors}
                FileClose $2
                ${ExitWhile}
            ${EndIf}
            ; Busmix is still ending
            ${If} $Update == 1
            ${AndIf} $3 < 60
                IntOp $3 $3 + 1
                Sleep 500
                ${Continue}
            ${EndIf}
            MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$0 is in use. Quit Busmix and close all music programs, then try again." /SD IDCANCEL IDRETRY +3
            !if "${un}" == ""
                ; nothing has changed, so it's the one that was there
                ${If} $Update == 1
                    Call Open
                ${EndIf}
            !endif
            SetErrorLevel 3
            Quit
        ${EndWhile}
    ${Next}
FunctionEnd
!macroend
!insertmacro Prepare "" .onInit
!insertmacro Prepare "un." un.onInit

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
    !insertmacro MUI_DESCRIPTION_TEXT ${VIRTUAL} "Lets other programs play to Busmix and record from it, with the free driver usbip-win2 ${USBIP_VERSION}. Windows has to restart after that."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

; Setups in %APPDATA%\Busmix stay.
Section "Uninstall"
    Call un.Free
    ; it may be another copy that music programs use
    ReadRegStr $0 HKLM "${ASIO}" ""
    ${If} $0 == "$INSTDIR\busmix_asio.dll"
        ${DisableX64FSRedirection}
        ExecWait '"$SYSDIR\regsvr32.exe" /s /u "$INSTDIR\busmix_asio.dll"'
        ${EnableX64FSRedirection}
    ${EndIf}
    Delete "$INSTDIR\busmix-ui.exe"
    Delete "$INSTDIR\busmix.exe"
    Delete "$INSTDIR\busmix-plugins.exe"
    Delete "$INSTDIR\busmix_asio.dll"
    Delete "$INSTDIR\WinSparkle.dll"
    ; from 0.10.0
    Delete "$INSTDIR\busmix.ico"
    Delete "$INSTDIR\LICENSE.txt"
    Delete "$INSTDIR\Libraries.txt"
    Delete "$INSTDIR\usbip-win2-LICENSE.txt"
    Delete "$INSTDIR\uninstall.exe"
    RMDir $INSTDIR
    Delete "$SMPROGRAMS\Busmix.lnk"
    DeleteRegKey HKLM "${ENTRY}"
    ; opening at login
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Busmix"
    DeleteRegKey HKCU "Software\Busmix\Updates"
    DeleteRegKey /ifempty HKCU "Software\Busmix"
SectionEnd
