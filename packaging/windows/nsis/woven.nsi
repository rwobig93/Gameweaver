; Gameweaver Woven setup (per machine, x64 or arm64). Built by scripts/ci/package-nsis.sh; the
; shared logic is in common.nsh, where the -D inputs are listed.

!define COMPONENT "woven"
!define TITLE "Woven"
!define BINARY "gw-woven.exe"

!include "${__FILEDIR__}\common.nsh"

Function .onInit
	Call GwInit
FunctionEnd

Section "Woven" SecMain
	Call GwBegin

	SetOutPath "$INSTDIR"
	File "${STAGE}\gw-woven.exe"
	File "${STAGE}\gw-shim.exe"
	File "${STAGE}\LICENSE"
	File "${STAGE}\THIRD_PARTY_LICENSES.md"
	File "${STAGE}\woven.example.toml"
	Call GwInstallHelper

	${If} $Upgrading == 1
		; Only updates need this folder, so its failure does not leave Woven stopped.
		nsExec::ExecToLog `"$INSTDIR\gw-woven.exe" service prepare-updates`
		Pop $R0
		${If} $R0 != 0
			DetailPrint "Warning: the folder for updates could not be prepared (exit code $R0), so updates from the web page will fail; fix the cause above and run this setup again"
		${EndIf}
		; Game servers keep running: they run from copies of gw-shim.exe below the Woven state.
		Call GwRegisterHelper
	${Else}
		DetailPrint "Creating the game accounts and registering the ${SERVICE} service"
		StrCpy $R2 `-Exe "$INSTDIR\gw-woven.exe" -ServiceSid ${SERVICE_SID}`
		!insertmacro GwSetupAction PrepareWoven "Preparing the game accounts and the service"
		Call GwRegisterHelper
	${EndIf}

	Call GwFinish
	${If} $Upgrading != 1
	${OrIf} $Resuming == 1
		DetailPrint "Next: enroll this host with the command the server shows in its Add host dialog:"
		DetailPrint `"$INSTDIR\gw-woven.exe" enroll --server <server> --ca-sha256 <fingerprint>`
	${EndIf}
SectionEnd
