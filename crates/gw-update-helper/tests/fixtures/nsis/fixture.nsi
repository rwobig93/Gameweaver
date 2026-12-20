; Minimal silent installer for the update helper's real-mechanism checks. It installs nothing
; but a record of how it was run: its command line (to see /S and /ALLOWDOWNGRADE=1) and the
; TMP and TEMP it got, which the helper points at a fresh dir in its work dir.
;
; makensis /DVERSION=1.3.0 fixture.nsi
!ifndef VERSION
  !error "pass /DVERSION=<x.y.z>"
!endif

Unicode true
Name "gameweaver-server ${VERSION}"
OutFile "gameweaver-server-${VERSION}-x86_64-pc-windows-msvc-setup.exe"
RequestExecutionLevel admin
InstallDir "$PROGRAMFILES64\Gameweaver\Server"
SilentInstall silent

Section
  SetOutPath "$INSTDIR"
  ReadEnvStr $0 TMP
  ReadEnvStr $1 TEMP
  FileOpen $2 "$INSTDIR\fixture-installer-${VERSION}.txt" w
  FileWrite $2 "version=${VERSION}$\r$\n"
  FileWrite $2 "cmdline=$CMDLINE$\r$\n"
  FileWrite $2 "tmp=$0$\r$\n"
  FileWrite $2 "temp=$1$\r$\n"
  FileClose $2
SectionEnd
