; Gameweaver server setup (per machine, x64 or arm64). Built by scripts/ci/package-nsis.sh; the
; shared logic is in common.nsh, where the -D inputs are listed. BUNDLE_DIR is the signed Woven
; bundle (woven-bundle.json, its signature and every file it lists).

!define COMPONENT "server"
!define TITLE "Server"
!define BINARY "gw-server.exe"
!define WITH_COMPONENTS

!ifndef BUNDLE_DIR
	!error "pass -DBUNDLE_DIR=<directory with the signed Woven bundle>"
!endif

!include "${__FILEDIR__}\common.nsh"

Section "Gameweaver server (required)" SecMain
	SectionIn RO
	Call GwBegin

	SetOutPath "$INSTDIR"
	File "${STAGE}\gw-server.exe"
	File "${STAGE}\LICENSE"
	File "${STAGE}\THIRD_PARTY_LICENSES.md"
	File "${STAGE}\server.example.toml"

	; The service is stopped on an upgrade, so files of two releases are never mixed.
	RMDir /r "$INSTDIR\woven-bundle"
	SetOutPath "$INSTDIR\woven-bundle"
	File /r "${BUNDLE_DIR}\*.*"
	SetOutPath "$INSTDIR"
	Call GwInstallHelper

	${If} $Upgrading == 1
		Call GwRegisterHelper
	${Else}
		StrCpy $R2 ""
		!insertmacro GwSetupAction WriteServerConfig "Writing the first server.toml"
		; Also secures the data directories, creates the key-encryption key and registers the
		; update helper service.
		DetailPrint "Registering the ${SERVICE} service"
		StrCpy $R1 `"$INSTDIR\gw-server.exe" service install --helper "${HELPER_EXE}"`
		!insertmacro GwRun "Registering the service"
	${EndIf}

	Call GwFinish
	${If} $Upgrading != 1
	${OrIf} $Resuming == 1
		; A server.toml kept from an earlier install can set another port.
		StrCpy $R4 7080
		StrCpy $R1 `"${POWERSHELL}" ${POWERSHELL_ARGS} -File "${SETUP_PS1}" -Action WebPort`
		nsExec::ExecToStack "$R1"
		Pop $R0
		Pop $R3
		${If} $R0 == 0
			IntOp $R4 $R3 + 0
		${EndIf}
		ReadEnvStr $R0 ProgramData
		DetailPrint "Open http://127.0.0.1:$R4 on this computer; the first-run setup token is in $R0\Gameweaver\data\setup-token"
	${EndIf}
SectionEnd

Section /o "Allow Woven hosts through Windows Firewall" SecFirewall
	StrCpy $R2 ""
	StrCpy $R1 `"${POWERSHELL}" ${POWERSHELL_ARGS} -File "${SETUP_PS1}" -Action ListenPort`
	nsExec::ExecToStack "$R1"
	Pop $R0
	Pop $R3
	${If} $R0 != 0
		DetailPrint "The Woven listener port could not be read: $R3"
		SetErrorLevel 5
		Abort "The Woven listener port could not be read"
	${EndIf}
	; The port is a number printed by gw-setup.ps1; nothing else reaches the command line.
	IntOp $R4 $R3 + 0
	DetailPrint "Adding the firewall rule for TCP $R4"
	nsExec::ExecToLog `"$WINDIR\System32\netsh.exe" advfirewall firewall delete rule name="Gameweaver Woven listener"`
	Pop $R0
	StrCpy $R1 `"$WINDIR\System32\netsh.exe" advfirewall firewall add rule name="Gameweaver Woven listener" dir=in action=allow protocol=TCP localport=$R4 program="$INSTDIR\gw-server.exe"`
	!insertmacro GwRun "Adding the firewall rule"
SectionEnd

Function .onInit
	Call GwInit
	${If} $Firewall == 1
		!insertmacro SelectSection ${SecFirewall}
	${EndIf}
FunctionEnd
