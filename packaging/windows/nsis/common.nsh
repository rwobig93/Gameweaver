; Shared by server.nsi and woven.nsi: per-machine installer, upgrade, uninstaller and the update
; helper hand-over.
;
; The including script defines COMPONENT (server or woven), TITLE (Server or Woven) and BINARY
; (gw-server.exe or gw-woven.exe) before the include, and WITH_COMPONENTS when the setup has
; optional sections. scripts/ci/package-nsis.sh passes the rest with -D:
;   VERSION      the release, for example 1.2.3 (a develop snapshot is 0.0.0-dev.<commit>)
;   VERSION_NUM  its numeric part, for example 1.2.3
;   ARCH         x86_64 or aarch64
;   STAGE        directory holding the files to install
;   SERVICE_SID  the SID of the component service (S-1-5-80-...)
;   OUTFILE      the setup executable to write
;
; Exit codes of the setup and the uninstaller:
;   0 done      1 canceled      2 downgrade refused (/ALLOWDOWNGRADE=1 lifts it)
;   3 wrong Windows architecture         4 running game servers, /STOPSERVERS=1 missing
;   5 a step failed, run it again        6 another install of this component exists, or the folder
;                                          cannot be used
;   7 the service did not start
;
; Silent switches (the setup also takes /S and /D=<install dir>, which must come last):
;   /ALLOWDOWNGRADE=1  install an older version over a newer one (rollbacks)
;   /FIREWALL=1        server: add the Windows Firewall rule for the Woven listener port
;   /SEEDSUMS=<file>   SHA256SUMS that lists this setup, for the rollback seed
;   /SEEDMANIFEST=<file>  woven: woven-bundle.json that lists this setup, for the rollback seed
;   /SEEDSIG=<file>    signature of that listing, default <listing>.minisig2
;   uninstall.exe: /PURGE=1 also deletes configuration and data, /STOPSERVERS=1 woven: stops
;   running game servers without asking

!ifndef COMPONENT
	!error "define COMPONENT before including common.nsh"
!endif
!ifndef TITLE
	!error "define TITLE before including common.nsh"
!endif
!ifndef BINARY
	!error "define BINARY before including common.nsh"
!endif
!ifndef VERSION
	!error "pass -DVERSION=<version>"
!endif
!ifndef VERSION_NUM
	!error "pass -DVERSION_NUM=<x.y.z>"
!endif
!ifndef ARCH
	!error "pass -DARCH=x86_64 or aarch64"
!endif
!ifndef STAGE
	!error "pass -DSTAGE=<directory>"
!endif
!ifndef SERVICE_SID
	!error "pass -DSERVICE_SID=<S-1-5-80-...>"
!endif
!ifndef OUTFILE
	!error "pass -DOUTFILE=<file>"
!endif

!if "${ARCH}" == "x86_64"
	!define ENV_ARCH "AMD64"
	!define OTHER_ARCH "aarch64"
!else if "${ARCH}" == "aarch64"
	!define ENV_ARCH "ARM64"
	!define OTHER_ARCH "x86_64"
!else
	!error "ARCH must be x86_64 or aarch64"
!endif

!define SERVICE "Gameweaver${TITLE}"
!define HELPER_SERVICE "GameweaverUpdate${TITLE}"
!define REG_APP "Software\Gameweaver\${TITLE}"
; The install dir of a first install that has not finished, a value of REG_APP. Only administrators
; can write the key, so a folder that holds it was filled by this setup.
!define REG_UNFINISHED "Unfinished"
!define REG_UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\Gameweaver${TITLE}"
!define HELPER_EXE "$INSTDIR\UpdateHelper\bin\${VERSION}\gw-update-helper.exe"
!define SETUP_PS1 "$INSTDIR\Setup\gw-setup.ps1"
!define POWERSHELL "$WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe"
!define POWERSHELL_ARGS "-NoProfile -NonInteractive -ExecutionPolicy Bypass"
; Full control for SYSTEM and Administrators, read and execute for Users and the service, nothing
; inherited: a service can never replace its own binaries.
!define INSTALL_SDDL "O:BAD:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)(A;OICI;0x1200a9;;;${SERVICE_SID})"

Unicode true
SetCompressor /SOLID lzma
RequestExecutionLevel admin
ManifestSupportedOS Win10
ManifestDPIAware true
CRCCheck on
XPStyle on
SetOverwrite on
AllowRootDirInstall false
ShowInstDetails show
ShowUninstDetails show

Name "Gameweaver ${TITLE}"
Caption "Gameweaver ${TITLE} ${VERSION}"
BrandingText "Gameweaver ${VERSION}"
OutFile "${OUTFILE}"
InstallDir "$PROGRAMFILES64\Gameweaver\${TITLE}"

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"
!include "Sections.nsh"
!include "FileFunc.nsh"
!include "WordFunc.nsh"

!insertmacro GetParameters
!insertmacro GetOptions
!insertmacro GetSize
!insertmacro VersionCompare
!insertmacro un.GetParameters
!insertmacro un.GetOptions

!define MUI_ABORTWARNING
!define MUI_ICON "${__FILEDIR__}\..\..\..\assets\brand\gameweaver-transparent.ico"
!define MUI_UNICON "${__FILEDIR__}\..\..\..\assets\brand\gameweaver-transparent.ico"
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${STAGE}\LICENSE"
!ifdef WITH_COMPONENTS
	!insertmacro MUI_PAGE_COMPONENTS
!endif
; An install that exists is upgraded, or finished, where it is.
!define MUI_PAGE_CUSTOMFUNCTION_PRE GwSkipIfInstalled
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE GwLeaveFolderPage
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

VIProductVersion "${VERSION_NUM}.0"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductName" "Gameweaver ${TITLE}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "CompanyName" "Gameweaver contributors"
VIAddVersionKey /LANG=${LANG_ENGLISH} "LegalCopyright" "Gameweaver contributors"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileDescription" "Gameweaver ${TITLE} setup"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductVersion" "${VERSION}"

Var Upgrading
Var Resuming
Var AllowDowngrade
Var StopServers
Var Purge
Var Firewall
Var SeedSums
Var SeedManifest
Var SeedSig

; Ends the setup or uninstaller with an exit code and, when not silent, a message.
!macro GwFail code message
	SetErrorLevel ${code}
	MessageBox MB_OK|MB_ICONSTOP "${message}" /SD IDOK
	Abort
!macroend

; Runs the command line in $R1 hidden, logging its output; a failure ends the install.
!macro GwRun what
	nsExec::ExecToLog "$R1"
	Pop $R0
	${If} $R0 != 0
		DetailPrint "${what} failed (exit code $R0)"
		Call GwExplainFailure
		SetErrorLevel 5
		Abort "${what} failed (exit code $R0)"
	${EndIf}
!macroend

; Runs an action of gw-setup.ps1 from the install dir; $R2 holds extra arguments.
!macro GwSetupAction action what
	StrCpy $R1 `"${POWERSHELL}" ${POWERSHELL_ARGS} -File "${SETUP_PS1}" -Action ${action} $R2`
	!insertmacro GwRun "${what}"
!macroend

#region installer

Function GwSkipIfInstalled
	${If} $Upgrading == 1
		Abort
	${EndIf}
FunctionEnd

; Runs the action in $R1 (CheckInstallDir or SecureInstallDir) of gw-setup.ps1 for $INSTDIR, with
; the extra arguments in $R2. Returns the exit code in $R0 and the message in $R3.
;
; The script runs from the temporary folder of the setup, which only administrators can write to:
; $INSTDIR is not trusted before this.
Function GwFolderAction
	SetRegView 64
	ReadRegStr $R4 HKLM "${REG_APP}" "${REG_UNFINISHED}"
	StrCpy $R5 "New"
	${If} $Upgrading == 1
		StrCpy $R5 "Installed"
	${ElseIf} $INSTDIR == "$PROGRAMFILES64\Gameweaver\${TITLE}"
	${OrIf} $INSTDIR == $R4
		StrCpy $R5 "Unfinished"
	${EndIf}
	InitPluginsDir
	File "/oname=$PLUGINSDIR\gw-setup.ps1" "${__FILEDIR__}\gw-setup.ps1"
	nsExec::ExecToStack `"${POWERSHELL}" ${POWERSHELL_ARGS} -File "$PLUGINSDIR\gw-setup.ps1" -Action $R1 -Path "$INSTDIR" -State $R5 $R2`
	Pop $R0
	Pop $R3
FunctionEnd

; Keeps the user on the folder page until the folder can be used.
Function GwLeaveFolderPage
	StrCpy $R1 "CheckInstallDir"
	StrCpy $R2 ""
	Call GwFolderAction
	${If} $R0 != 0
		MessageBox MB_OK|MB_ICONEXCLAMATION "$R3"
		Abort
	${EndIf}
FunctionEnd

; Says what a failed setup leaves behind; the next run continues from it.
Function GwExplainFailure
	${If} $Upgrading == 1
	${AndIf} $Resuming != 1
		DetailPrint "The upgrade did not finish and the ${SERVICE} service may be stopped. Configuration and data were kept."
	${Else}
!if "${COMPONENT}" == "woven"
		DetailPrint "The install did not finish. The accounts gameweaver-game and gameweaver-steam may remain."
!endif
		DetailPrint "Program files in $INSTDIR and folders below %ProgramData%\Gameweaver may remain."
	${EndIf}
	DetailPrint "Nothing has to be removed: fix the cause and run this setup again."
FunctionEnd

; Decides what to do with a ${SERVICE} that the registry does not list as installed by a setup.
;   service, and a setup began to fill $INSTDIR     finish that install: the service is registered
;                                                   last, so only the steps of an upgrade are left
;   service otherwise                               refuse: a zip install, or another folder
;   no service                                      a first install, also over one that failed in the
;                                                   default folder or in one a setup began to fill.
;                                                   GwFolderAction refuses any other used folder
Function GwInspectUnregistered
	ReadRegStr $R4 HKLM "${REG_APP}" "${REG_UNFINISHED}"
	${If} $R4 != ""
	${AndIf} $INSTDIR == "$PROGRAMFILES64\Gameweaver\${TITLE}"
		StrCpy $INSTDIR $R4
	${EndIf}

	ReadRegStr $R5 HKLM "SYSTEM\CurrentControlSet\Services\${SERVICE}" "ImagePath"
	${If} $R5 != ""
		; The program path is quoted when it holds a space and is followed by its arguments.
		StrCpy $R6 $R5 1
		${If} $R6 == `"`
			StrCpy $R5 $R5 "" 1
		${EndIf}
		StrLen $R6 "$INSTDIR\${BINARY}"
		StrCpy $R6 $R5 $R6
		${If} $R6 != "$INSTDIR\${BINARY}"
			!insertmacro GwFail 6 "The service ${SERVICE} already runs $R5. Uninstall that Gameweaver ${TITLE} first."
		${EndIf}
		${If} $R4 != $INSTDIR
			!insertmacro GwFail 6 "A Gameweaver ${TITLE} from the zip release is installed in $INSTDIR. Remove it with uninstall.ps1 before using this setup."
		${EndIf}
		StrCpy $Upgrading 1
		StrCpy $Resuming 1
	${EndIf}
FunctionEnd

; The setup's own checks: architecture, switches and an existing install.
Function GwInit
	${IfNot} ${RunningX64}
		!insertmacro GwFail 3 "Gameweaver ${TITLE} needs 64-bit Windows."
	${EndIf}
	SetRegView 64

	ReadEnvStr $R0 PROCESSOR_ARCHITEW6432
	${If} $R0 == ""
		ReadEnvStr $R0 PROCESSOR_ARCHITECTURE
	${EndIf}
	${If} $R0 != "${ENV_ARCH}"
		!insertmacro GwFail 3 "This setup is for ${ARCH} Windows. Use the ${OTHER_ARCH} setup on this computer."
	${EndIf}

	${GetParameters} $R0
	${GetOptions} $R0 "/ALLOWDOWNGRADE=" $AllowDowngrade
	${GetOptions} $R0 "/FIREWALL=" $Firewall
	${GetOptions} $R0 "/SEEDSUMS=" $SeedSums
	${GetOptions} $R0 "/SEEDMANIFEST=" $SeedManifest
	${GetOptions} $R0 "/SEEDSIG=" $SeedSig
	ClearErrors

	StrCpy $Upgrading 0
	StrCpy $Resuming 0
	ReadRegStr $R1 HKLM "${REG_APP}" "InstallDir"
	${If} $R1 != ""
		StrCpy $Upgrading 1
		${If} $INSTDIR == "$PROGRAMFILES64\Gameweaver\${TITLE}"
			StrCpy $INSTDIR $R1
		${ElseIf} $INSTDIR != $R1
			!insertmacro GwFail 6 "Gameweaver ${TITLE} is installed in $R1. Uninstall it first to install somewhere else."
		${EndIf}
		ReadRegStr $R2 HKLM "${REG_APP}" "VersionNumber"
		${VersionCompare} "${VERSION_NUM}" "$R2" $R3
		${If} $R3 == 2
		${AndIf} $AllowDowngrade != 1
			!insertmacro GwFail 2 "Gameweaver ${TITLE} $R2 is installed and this setup installs the older ${VERSION_NUM}. Install the newer version or uninstall first."
		${EndIf}
	${Else}
		Call GwInspectUnregistered
	${EndIf}

	; Without the folder page nobody could choose another folder later.
	${If} ${Silent}
		StrCpy $R1 "CheckInstallDir"
		StrCpy $R2 ""
		Call GwFolderAction
		${If} $R0 == 6
			!insertmacro GwFail 6 "$R3"
		${ElseIf} $R0 != 0
			!insertmacro GwFail 5 "The folder $INSTDIR could not be checked: $R3"
		${EndIf}
	${EndIf}
FunctionEnd

Function GwStopService
	${If} ${FileExists} "$INSTDIR\${BINARY}"
		DetailPrint "Stopping the ${SERVICE} service"
		; Waits for the stop; a missing or stopped service only returns an error.
		nsExec::ExecToLog `"$INSTDIR\${BINARY}" service stop`
		Pop $R0
	${EndIf}
FunctionEnd

; Locks the install directory down, stops the service of an existing install and installs the
; setup script and the install kind. A folder that is refused was not changed, and no program in it
; has run.
Function GwBegin
	; The sections run on their own thread: System32 must be the native one there, so the tools
	; below are the 64-bit (or arm64) ones.
	${DisableX64FSRedirection}
	SetRegView 64

	; The DACL goes on before any file is copied so every file inherits it.
	DetailPrint "Securing $INSTDIR"
	StrCpy $R1 "SecureInstallDir"
	StrCpy $R2 `-Sddl "${INSTALL_SDDL}"`
	Call GwFolderAction
	${If} $R0 == 6
		DetailPrint "$R3"
		!insertmacro GwFail 6 "$R3"
	${ElseIf} $R0 != 0
		DetailPrint "Securing $INSTDIR failed (exit code $R0): $R3"
		Call GwExplainFailure
		SetErrorLevel 5
		Abort "Securing $INSTDIR failed (exit code $R0)"
	${EndIf}

	${If} $Upgrading == 1
		Call GwStopService
	${Else}
		WriteRegStr HKLM "${REG_APP}" "${REG_UNFINISHED}" "$INSTDIR"
	${EndIf}

	SetOutPath "$INSTDIR\Setup"
	File "${__FILEDIR__}\gw-setup.ps1"
	SetOutPath "$INSTDIR"
	; The update helper selects the artifact kind from this file.
	FileOpen $R0 "$INSTDIR\install-kind" w
	FileWrite $R0 "nsis$\n"
	FileClose $R0
FunctionEnd

; Each helper version gets its own directory; the one of a running helper is never touched. Before
; an install has finished no helper runs, and one that is there may be incomplete.
Function GwInstallHelper
	${If} $Upgrading == 1
	${AndIf} $Resuming != 1
	${AndIf} ${FileExists} "${HELPER_EXE}"
		Return
	${EndIf}
	SetOutPath "$INSTDIR\UpdateHelper\bin\${VERSION}"
	File "${STAGE}\gw-update-helper.exe"
	SetOutPath "$INSTDIR"
FunctionEnd

; Points the helper service at this version's helper.
Function GwRegisterHelper
	DetailPrint "Registering the update helper service"
	StrCpy $R1 `"${HELPER_EXE}" service install --component ${COMPONENT}`
	!insertmacro GwRun "Registering the update helper service"
FunctionEnd

; Keeps this setup as the rollback source of the next update. Failures only warn: the install
; is complete and the command can be run later.
Function GwSeed
	ReadEnvStr $R2 ProgramData
	StrLen $R3 "$R2\Gameweaver\UpdateHelper\"
	StrCpy $R4 "$EXEDIR\" $R3
	${If} $R4 == "$R2\Gameweaver\UpdateHelper\"
		DetailPrint "Run by the update helper: it keeps this setup as the rollback source itself"
		Return
	${EndIf}

	StrCpy $R5 ""
	${If} $SeedManifest != ""
		StrCpy $R5 `--bundle-manifest "$SeedManifest"`
	${ElseIf} $SeedSums != ""
		StrCpy $R5 `--sums "$SeedSums"`
	${ElseIf} ${FileExists} "$EXEDIR\SHA256SUMS"
		StrCpy $R5 `--sums "$EXEDIR\SHA256SUMS"`
	!if "${COMPONENT}" == "woven"
	${ElseIf} ${FileExists} "$EXEDIR\woven-bundle.json"
		StrCpy $R5 `--bundle-manifest "$EXEDIR\woven-bundle.json"`
	!endif
	${EndIf}
	${If} $R5 == ""
		DetailPrint "No signed SHA256SUMS next to this setup, so it is not kept as the rollback source."
		DetailPrint `Later, as administrator: "${HELPER_EXE}" seed-package --component ${COMPONENT} --package <this setup> --sums <SHA256SUMS>`
		Return
	${EndIf}
	${If} $SeedSig != ""
		StrCpy $R5 `$R5 --signature "$SeedSig"`
	${EndIf}

	DetailPrint "Keeping this setup as the rollback source"
	nsExec::ExecToLog `"${HELPER_EXE}" seed-package --component ${COMPONENT} --package "$EXEPATH" $R5`
	Pop $R0
	${If} $R0 != 0
		DetailPrint "Warning: the rollback source was not kept (exit code $R0); the first update cannot roll back until seed-package is run"
	${EndIf}
FunctionEnd

; The uninstaller, the registry entries (including Apps and features) and the service start.
Function GwFinish
	WriteUninstaller "$INSTDIR\uninstall.exe"
	WriteRegStr HKLM "${REG_APP}" "InstallDir" "$INSTDIR"
	WriteRegStr HKLM "${REG_APP}" "Version" "${VERSION}"
	WriteRegStr HKLM "${REG_APP}" "VersionNumber" "${VERSION_NUM}"
	DeleteRegValue HKLM "${REG_APP}" "${REG_UNFINISHED}"

	WriteRegStr HKLM "${REG_UNINSTALL}" "DisplayName" "Gameweaver ${TITLE}"
	WriteRegStr HKLM "${REG_UNINSTALL}" "DisplayVersion" "${VERSION}"
	WriteRegStr HKLM "${REG_UNINSTALL}" "Publisher" "Gameweaver contributors"
	WriteRegStr HKLM "${REG_UNINSTALL}" "InstallLocation" "$INSTDIR"
	WriteRegStr HKLM "${REG_UNINSTALL}" "DisplayIcon" "$INSTDIR\${BINARY}"
	WriteRegStr HKLM "${REG_UNINSTALL}" "UninstallString" `"$INSTDIR\uninstall.exe"`
	WriteRegStr HKLM "${REG_UNINSTALL}" "QuietUninstallString" `"$INSTDIR\uninstall.exe" /S`
	WriteRegDWORD HKLM "${REG_UNINSTALL}" "NoModify" 1
	WriteRegDWORD HKLM "${REG_UNINSTALL}" "NoRepair" 1
	${GetSize} "$INSTDIR" "/S=0K" $R0 $R1 $R2
	WriteRegDWORD HKLM "${REG_UNINSTALL}" "EstimatedSize" $R0

	Call GwSeed

	DetailPrint "Starting the ${SERVICE} service"
	StrCpy $R1 `"$INSTDIR\${BINARY}" service start`
	nsExec::ExecToLog "$R1"
	Pop $R0
	${If} $R0 != 0
		DetailPrint "The ${SERVICE} service did not start (exit code $R0); read the newest log below %ProgramData%\Gameweaver"
		DetailPrint "Everything is installed: fix the cause and start the service, or run this setup again."
		SetErrorLevel 7
		Abort "The ${SERVICE} service did not start (exit code $R0)"
	${EndIf}
FunctionEnd

#endregion installer

#region uninstaller

Function un.onInit
	${IfNot} ${RunningX64}
		!insertmacro GwFail 3 "Gameweaver ${TITLE} needs 64-bit Windows."
	${EndIf}
	SetRegView 64
	${un.GetParameters} $R0
	${un.GetOptions} $R0 "/PURGE=" $Purge
	${un.GetOptions} $R0 "/STOPSERVERS=" $StopServers
	ClearErrors

	; The directory comes from the uninstaller's location (or _?=); only the registered one is
	; ever deleted.
	ReadRegStr $R1 HKLM "${REG_APP}" "InstallDir"
	${If} $R1 == ""
	${OrIf} $R1 != $INSTDIR
		!insertmacro GwFail 6 "$INSTDIR is not the registered Gameweaver ${TITLE} install directory, so nothing is removed."
	${EndIf}
FunctionEnd

Section "Uninstall"
	${DisableX64FSRedirection}
	SetRegView 64
	ReadEnvStr $R9 ProgramData
	StrCpy $R9 "$R9\Gameweaver"

!if "${COMPONENT}" == "woven"
	; Game servers outlive Woven, so they are stopped only on request.
	StrCpy $R1 `"${POWERSHELL}" ${POWERSHELL_ARGS} -File "${SETUP_PS1}" -Action ListGames`
	nsExec::ExecToStack "$R1"
	Pop $R0
	Pop $R2
	${If} $R0 != 0
		!insertmacro GwFail 5 "The running game servers could not be listed: $R2"
	${EndIf}
	${If} $R2 != ""
		${If} $StopServers != 1
			${If} ${Silent}
				!insertmacro GwFail 4 "Game servers are running; run uninstall.exe /S /STOPSERVERS=1 to stop them and uninstall."
			${EndIf}
			MessageBox MB_YESNO|MB_ICONEXCLAMATION "These game server processes are running:$\r$\n$\r$\n$R2$\r$\n$\r$\nStop them and uninstall Woven?" IDYES stop_games
			!insertmacro GwFail 1 "Canceled; the game servers keep running and nothing was removed."
			stop_games:
		${EndIf}
	${EndIf}
!endif

	${If} $Purge != 1
		${IfNot} ${Silent}
			StrCpy $R3 "Also delete the configuration and data below $R9?"
!if "${COMPONENT}" == "server"
			StrCpy $R3 "$R3$\r$\n$\r$\nThis includes the key file; encrypted secrets in a database backup cannot be read without it."
!endif
			MessageBox MB_YESNO|MB_ICONEXCLAMATION|MB_DEFBUTTON2 "$R3" IDNO keep_data
			StrCpy $Purge 1
			keep_data:
		${EndIf}
	${EndIf}

	DetailPrint "Stopping the ${SERVICE} service"
	nsExec::ExecToLog `"$INSTDIR\${BINARY}" service stop`
	Pop $R0
!if "${COMPONENT}" == "woven"
	StrCpy $R2 ""
	StrCpy $R1 `"${POWERSHELL}" ${POWERSHELL_ARGS} -File "${SETUP_PS1}" -Action StopGames`
	nsExec::ExecToLog "$R1"
	Pop $R0
!endif
	DetailPrint "Removing the services"
	nsExec::ExecToLog `"$WINDIR\System32\net.exe" stop ${HELPER_SERVICE}`
	Pop $R0
	nsExec::ExecToLog `"${HELPER_EXE}" service uninstall --component ${COMPONENT}`
	Pop $R0
	nsExec::ExecToLog `"$WINDIR\System32\sc.exe" delete ${HELPER_SERVICE}`
	Pop $R0
	nsExec::ExecToLog `"$INSTDIR\${BINARY}" service uninstall`
	Pop $R0
	nsExec::ExecToLog `"$WINDIR\System32\sc.exe" delete ${SERVICE}`
	Pop $R0
!if "${COMPONENT}" == "server"
	nsExec::ExecToLog `"$WINDIR\System32\netsh.exe" advfirewall firewall delete rule name="Gameweaver Woven listener"`
	Pop $R0
!endif

!if "${COMPONENT}" == "woven"
	${If} $Purge == 1
		StrCpy $R2 ""
		StrCpy $R1 `"${POWERSHELL}" ${POWERSHELL_ARGS} -File "${SETUP_PS1}" -Action RemoveAccounts`
		nsExec::ExecToLog "$R1"
		Pop $R0
	${EndIf}
!endif

	DetailPrint "Removing $INSTDIR"
	SetOutPath "$TEMP"
	; Only what the setup wrote, and folders only when they are empty: versions before 0.5.0 could
	; be installed into a folder that holds other files.
	Delete "$INSTDIR\${BINARY}"
!if "${COMPONENT}" == "woven"
	Delete "$INSTDIR\gw-shim.exe"
!else
	; The setup replaces this folder as a whole, so every file in it is its own.
	Delete "$INSTDIR\woven-bundle\*.*"
	RMDir "$INSTDIR\woven-bundle"
!endif
	Delete "$INSTDIR\LICENSE"
	Delete "$INSTDIR\THIRD_PARTY_LICENSES.md"
	Delete "$INSTDIR\${COMPONENT}.example.toml"
	Delete "$INSTDIR\install-kind"
	Delete "$INSTDIR\Setup\gw-setup.ps1"
	RMDir "$INSTDIR\Setup"
	FindFirst $R1 $R2 "$INSTDIR\UpdateHelper\bin\*.*"
	${DoWhile} $R2 != ""
		${If} $R2 != "."
		${AndIf} $R2 != ".."
			Delete "$INSTDIR\UpdateHelper\bin\$R2\gw-update-helper.exe"
			RMDir "$INSTDIR\UpdateHelper\bin\$R2"
		${EndIf}
		FindNext $R1 $R2
	${Loop}
	FindClose $R1
	RMDir "$INSTDIR\UpdateHelper\bin"
	RMDir "$INSTDIR\UpdateHelper"
	${If} $INSTDIR == "$PROGRAMFILES64\Gameweaver\${TITLE}"
		; From install.ps1, which uses only this folder: the setup can finish its failed install.
		Delete "$INSTDIR\README.txt"
	${EndIf}
	Delete "$INSTDIR\uninstall.exe"
	RMDir "$INSTDIR"
	${If} ${FileExists} "$INSTDIR\*.*"
		DetailPrint "Kept $INSTDIR, because it holds files that this setup did not install"
	${EndIf}
	DeleteRegKey HKLM "${REG_UNINSTALL}"
	DeleteRegKey HKLM "${REG_APP}"
	DeleteRegKey /ifempty HKLM "Software\Gameweaver"

	${If} $Purge == 1
		DetailPrint "Deleting the configuration and data below $R9"
		RMDir /r "$R9\UpdateHelper\${COMPONENT}"
!if "${COMPONENT}" == "server"
		Delete "$R9\server.toml"
		Delete "$R9\kek"
		RMDir /r "$R9\data"
		RMDir /r "$R9\logs"
		RMDir /r "$R9\Server"
!else
		RMDir /r "$R9\Woven"
!endif
	${EndIf}
	RMDir "$R9\UpdateHelper"
	RMDir "$R9"
	RMDir "$PROGRAMFILES64\Gameweaver"

	${If} $Purge != 1
		DetailPrint "Kept the configuration and data below $R9"
	${EndIf}
SectionEnd

#endregion uninstaller
