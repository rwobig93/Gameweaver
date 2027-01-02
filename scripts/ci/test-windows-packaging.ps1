<#
.SYNOPSIS
Tests the Windows install script helpers and the zip packaging script without elevation.

.DESCRIPTION
Dot-sources packaging/windows/install.ps1 and checks its pure helpers (service SID, quoting, zip
confinement, certificate public-key hash, stamp placeholders, download addresses, what reaches
the standard input of a program, the update helper of a repeated install, the owner checks and the
order of a first server install), the install folder checks of gw-setup.ps1 and the registry cleanup
of uninstall.ps1 (on a key below HKCU), then runs scripts/ci/package-zip.ps1 against a fake release layout and checks the stamped script. When
openssl is on PATH it also starts a local TLS 1.3 server and checks that the pinned client
accepts the pinned certificate authority, refuses another pin and refuses a wrong host name, and
checks the redirect rules of release downloads and that the pinned client follows none. The
fallback to the second download address is checked against two such servers: every answer that
switches hosts and every one that stops. The argument checks of a run and the order of
installing with -Enroll are checked on a copy of the script that skips the elevation check, with
the download and the install replaced.

Exit: 0 all checks passed; 1 a check failed.
Set GW_REQUIRE_TLS_CASES=1 to fail instead of skipping the pinned client cases when openssl is missing.

.EXAMPLE
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\ci\test-windows-packaging.ps1

.NOTES
Author: Gameweaver contributors
Source: scripts/ci/test-windows-packaging.ps1
#>
[CmdletBinding()]
param()

Set-StrictMode -Version 2.0
$ErrorActionPreference = "Stop"

#region Classes

class Check {
	static [int] $Failures = 0

	static [void] That([bool]$condition, [string]$name) {
		if ($condition) {
			Write-Host "PASS $name" -ForegroundColor Green
		} else {
			Write-Host "FAIL $name" -ForegroundColor Red
			[Check]::Failures++
		}
	}

	static [void] Throws([scriptblock]$action, [string]$pattern, [string]$name) {
		try {
			& $action
			[Check]::That($false, "$name (no error)")
		} catch {
			[Check]::That(($_.Exception.Message -match $pattern), "$name ($($_.Exception.Message))")
		}
	}
}

# A release on two hosts, as files of complete HTTP responses that openssl s_server -HTTP sends
# as they are. The first host has the GitHub layout, the fallback the generic registry layout.
class ReleaseNet {
	static [string] $Name = "gameweaver-server-1.2.3-x86_64-pc-windows-msvc.zip"
	static [string] $CheckerName = "gameweaver-verify-1.2.3-x86_64-pc-windows-msvc.exe"
	[string] $Root
	[string] $Checker

	ReleaseNet([string]$root, [string]$checker) {
		$this.Root = $root
		$this.Checker = $checker
	}

	[string] Dir([string]$hostName) {
		$layout = if ($hostName -eq "gh") { "gh\releases\download\v1.2.3" } else { "gl\gameweaver\1.2.3" }
		return Join-Path $this.Root $layout
	}

	[void] Respond([string]$hostName, [string]$file, [string]$head, [byte[]]$body) {
		$bytes = New-Object Collections.Generic.List[byte]
		$bytes.AddRange([Text.Encoding]::ASCII.GetBytes("HTTP/1.0 $head`r`n`r`n"))
		$bytes.AddRange($body)
		[IO.File]::WriteAllBytes((Join-Path $this.Dir($hostName) $file), $bytes.ToArray())
	}

	[void] Publish([string]$hostName, [string]$file, [byte[]]$body) {
		$this.Respond($hostName, $file, "200 OK", $body)
	}

	# The zip with its signed checksums; the stand-in signature is the SHA-256 of the signed file.
	[void] Release([string]$hostName, [string]$content) {
		$zip = [Text.Encoding]::ASCII.GetBytes($content)
		$sums = [Text.Encoding]::ASCII.GetBytes("$([ReleaseNet]::Hash($zip))  $([ReleaseNet]::Name)`n")
		$this.Publish($hostName, [ReleaseNet]::Name, $zip)
		$this.Publish($hostName, "SHA256SUMS", $sums)
		$this.Publish($hostName, "SHA256SUMS.minisig2", [Text.Encoding]::ASCII.GetBytes([ReleaseNet]::Hash($sums)))
	}

	[void] Reset() {
		foreach ($hostName in @("gh", "gl")) {
			[void][IO.Directory]::CreateDirectory($this.Dir($hostName))
			$this.Release($hostName, "release zip")
			$this.Publish($hostName, [ReleaseNet]::CheckerName, [IO.File]::ReadAllBytes($this.Checker))
		}
	}

	static [string] Hash([byte[]]$bytes) {
		$sha = [Security.Cryptography.SHA256]::Create()
		return [BitConverter]::ToString($sha.ComputeHash($bytes)).Replace("-", "").ToLowerInvariant()
	}
}

# Runs Invoke-Main of a copy of install.ps1 that needs no elevation, in a process of its own.
# Downloading and installing are replaced by stand-ins that print TRACE lines; gw-woven.exe is a
# stand-in that records its arguments and standard input.
class InstallRun {
	[string] $Root
	[string] $Script
	[string] $Probe
	[string] $Zip
	[string] $Record

	InstallRun([string]$install, [string]$root) {
		$this.Root = $root
		$this.Script = Join-Path $root "install.ps1"
		$this.Probe = Join-Path $root "probe.ps1"
		$this.Zip = Join-Path $root "release.zip"
		$this.Record = Join-Path $root "enroll.txt"
		$woven = Join-Path $root "pf\Gameweaver\Woven"
		[void][IO.Directory]::CreateDirectory($woven)
		$text = [IO.File]::ReadAllText($install)
		foreach ($line in @('return ([Security.Principal.WindowsPrincipal]$identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)', '[Platform]::SetAcl($path, "O:BAD:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")')) {
			if (-not $text.Contains($line)) {
				throw "install.ps1 no longer holds the line the test replaces: $line"
			}
		}
		$text = $text.Replace('return ([Security.Principal.WindowsPrincipal]$identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)', 'return $true')
		$text = $text.Replace('[Platform]::SetAcl($path, "O:BAD:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")', '')
		[IO.File]::WriteAllText($this.Script, $text)
		Set-Content -LiteralPath $this.Probe -Value @'
param([string]$ProbeScript, [string]$ProbeArguments, [string]$ProbeZip)
$env:GW_TEST_ZIP = $ProbeZip
$sets = Get-Content -LiteralPath $ProbeArguments -Raw | ConvertFrom-Json
foreach ($set in @($sets)) {
	Write-Host "CASE"
	& {
		$splat = @{}
		$set.PSObject.Properties | ForEach-Object { $splat[$_.Name] = $_.Value }
		. $ProbeScript @splat
		function Resolve-ReleaseZip { Write-Host "TRACE download from $([Stamp]::Registry) fallback '$([Stamp]::Fallback)'"; return $env:GW_TEST_ZIP }
		function Read-ZipVersion { return "1.2.3" }
		function Install-Woven { Write-Host "TRACE install" }
		try { Invoke-Main } catch { Write-Host "FAILURE: $($_.Exception.Message)" }
	}
}
'@
		Compress-Archive -LiteralPath $this.Script -DestinationPath $this.Zip
		$source = Join-Path $root "woven.cs"
		Set-Content -LiteralPath $source -Value @'
using System;
using System.IO;
class Woven {
	static int Main(string[] args) {
		File.WriteAllText(Environment.GetEnvironmentVariable("GW_TEST_RECORD"), string.Join(" ", args) + "\n" + Console.In.ReadToEnd());
		return Environment.GetEnvironmentVariable("GW_TEST_FAIL") == "1" ? 3 : 0;
	}
}
'@
		$null = & "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo "/out:$(Join-Path $woven "gw-woven.exe")" $source
	}

	# The output of one run per argument set, each starting with CASE, in one process; an empty
	# token leaves GW_ENROLL_TOKEN unset.
	[string] Invoke([object[]]$argumentSets, [string]$token) {
		Remove-Item -LiteralPath $this.Record -ErrorAction SilentlyContinue
		$file = Join-Path $this.Root "arguments.json"
		ConvertTo-Json -InputObject $argumentSets | Set-Content -LiteralPath $file
		$programFiles = $env:ProgramW6432
		$env:ProgramW6432 = Join-Path $this.Root "pf"
		$env:GW_TEST_RECORD = $this.Record
		if ($token) {
			$env:GW_ENROLL_TOKEN = $token
		}
		try {
			return (& powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $this.Probe -ProbeScript $this.Script -ProbeArguments $file -ProbeZip $this.Zip 2>&1 | Out-String) -replace "\r?\n", " "
		} finally {
			$env:ProgramW6432 = $programFiles
			Remove-Item -Path Env:GW_TEST_RECORD, Env:GW_ENROLL_TOKEN -ErrorAction SilentlyContinue
		}
	}
}

#endregion Classes

#region Script Execution

try {
	$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
	$install = Join-Path $root "packaging\windows\install.ps1"
	$work = Join-Path ([IO.Path]::GetTempPath()) ("gw-pkgtest-" + [Guid]::NewGuid().ToString("N"))
	New-Item -ItemType Directory -Path $work | Out-Null
	foreach ($name in @("GW_DOWNLOAD_BASE", "GW_REGISTRY_BASE", "CI_API_V4_URL", "CI_PROJECT_ID")) {
		Remove-Item -Path "Env:$name" -ErrorAction SilentlyContinue
	}
	. $install -Component server

	[Native]::Load()

	[Check]::That(([Platform]::ServiceSid("TrustedInstaller") -eq "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"), "service SID matches the known TrustedInstaller value")
	[Check]::That(([Platform]::Quote('a b') -eq '"a b"'), "arguments with spaces are quoted")
	[Check]::That(([Platform]::Quote('say "hi"') -eq '"say \"hi\""'), "embedded quotes are escaped")
	[Check]::That(([Platform]::Quote('C:\dir\') -eq '"C:\dir\\"'), "a trailing backslash is doubled")
	[Check]::That(([Platform]::SemverOf("gw-server 1.2.3-rc.1") -eq "1.2.3-rc.1"), "the version is read from the version command")
	[Check]::That(-not [Stamp]::IsSet("@VERSION@"), "a placeholder is not a stamp")
	[Check]::That([Stamp]::IsSet("1.0.0"), "a value is a stamp")
	[Check]::That(([Platform]::RandomSecret(40).Length -eq 40), "generated secrets have the asked length")
	[Check]::That(([Platform]::InstallDirSddl("server") -match "A;OICI;0x1200a9;;;S-1-5-80-"), "the service gets read and execute on the install dir")
	[Check]::That(([Platform]::InstallDirSddl("server") -notmatch "0x1301bf"), "the service never gets write access to the install dir")

	$weak = @(1..300 | ForEach-Object { [Platform]::RandomSecret(40) } | Where-Object { $_ -cnotmatch "[A-Z]" -or $_ -cnotmatch "[a-z]" -or $_ -notmatch "[0-9]" })
	[Check]::That(($weak.Count -eq 0), "generated secrets meet the password rules of Windows")
	[Check]::That(([Platform]::InstallKindSddl("woven") -cmatch "^O:BAD:P\(A;;FA;;;SY\)\(A;;FA;;;BA\)\(A;;FR;;;S-1-5-80-[0-9-]+\)$"), "the service can only read the install kind")

	# A byte order mark before the first line would become part of a password or the token.
	$echo = Join-Path $work "echo.exe"
	$echoSource = Join-Path $work "echo.cs"
	Set-Content -LiteralPath $echoSource -Value @'
using System;
using System.IO;
class Echo {
	static void Main() {
		MemoryStream bytes = new MemoryStream();
		Console.OpenStandardInput().CopyTo(bytes);
		Console.Write("BYTES " + BitConverter.ToString(bytes.ToArray()));
	}
}
'@
	$null = & "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo "/out:$echo" $echoSource
	$stdinProbe = Join-Path $work "stdin-probe.ps1"
	Set-Content -LiteralPath $stdinProbe -Value @'
param([string]$Install, [string]$Setup, [string]$Echo)
# The console is shared with the test, so its code page is set back at the end.
$previous = [Console]::InputEncoding
[Console]::InputEncoding = [Text.Encoding]::UTF8
. $Install -Component server
[void][Platform]::Run($Echo, @(), "ab`n", $false)
# gw-setup.ps1 runs its action when it is loaded, so only its classes are taken.
$ast = [Management.Automation.Language.Parser]::ParseFile($Setup, [ref]$null, [ref]$null)
$classes = $ast.FindAll({ param($node) $node -is [Management.Automation.Language.TypeDefinitionAst] -and $node.Name -in @("Logger", "Runner") }, $true)
& ([scriptblock]::Create(($classes.Extent.Text -join "`n") + "`n[void][Runner]::Run('$Echo', @(), `"ab``n`")"))
Write-Host "CODE PAGE $([Console]::InputEncoding.CodePage)"
[Console]::InputEncoding = $previous
'@
	$setupScript = Join-Path $root "packaging\windows\nsis\gw-setup.ps1"
	$received = & powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $stdinProbe -Install $install -Setup $setupScript -Echo $echo 2>&1 | Out-String
	[Check]::That(([regex]::Matches($received, "BYTES 61-62-0A\s").Count -eq 2), "a program gets its standard input without a byte order mark ($($received.Trim() -replace '\s+', ' '))")
	[Check]::That(($received -match "CODE PAGE 65001"), "the input code page of the console is set back")

	# A repeated install replaces a helper of the same version that is damaged or of another build.
	$stage = Join-Path $work "helper-stage"
	New-Item -ItemType Directory -Path $stage | Out-Null
	Set-Content -LiteralPath (Join-Path $stage "gw-update-helper.exe") -Value "first build"
	$deployer = [Deployer]::new("woven", $work)
	$deployer.InstallDir = Join-Path $work "helper-install\HelperTest"
	$installed = $deployer.InstallHelper($stage, "1.2.3")
	[Check]::That(((Get-Content -LiteralPath $installed) -ceq "first build"), "the update helper is installed below its version")
	Set-Content -LiteralPath (Join-Path $stage "gw-update-helper.exe") -Value "second build"
	[Check]::That(($deployer.InstallHelper($stage, "1.2.3") -eq $installed -and (Get-Content -LiteralPath $installed) -ceq "second build"), "another build of the same helper version is replaced")

	# The folder checks of the setup, on the real script in a process of its own.
	$folders = Join-Path $work "folders"
	$me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
	$used = Join-Path $folders "used"
	New-Item -ItemType Directory -Path $used, (Join-Path $folders "empty") | Out-Null
	Set-Content -LiteralPath (Join-Path $used "holiday.jpg") -Value "mine"
	$null = & cmd.exe /c mklink /J (Join-Path $folders "junction") (Join-Path $folders "empty")
	$folderRun = {
		param([string]$action, [string]$path, [string]$state, [string[]]$extra = @())
		$script:said = & powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $setupScript -Action $action -Path $path -State $state @extra 2>&1 | Out-String
		return $LASTEXITCODE
	}
	foreach ($case in @(
			@("missing\deeper", "New", 0, "a new folder is accepted"),
			@("empty", "New", 0, "an empty folder is accepted"),
			@("used", "New", 6, "a folder with other files is refused"),
			@("used\holiday.jpg", "New", 6, "a file is refused"),
			@("junction", "New", 6, "a link is refused"),
			@("junction\below", "New", 6, "a folder below a link is refused"),
			@("used\..\empty", "New", 6, "a path with .. is refused"),
			@("used", "Unfinished", 0, "the folder of an unfinished install may hold files"),
			@("junction", "Unfinished", 6, "a link is refused for an unfinished install"),
			@("used", "Installed", 0, "the folder of an install may hold files"))) {
		$code = & $folderRun "CheckInstallDir" (Join-Path $folders $case[0]) $case[1]
		[Check]::That(($code -eq $case[2]), "$($case[3]) (exit ${code}: $($script:said.Trim()))")
	}
	foreach ($path in @("C:\", "C:relative", "relative", "\\localhost\share\gw", "\\?\C:\gw", "C:/gw")) {
		$code = & $folderRun "CheckInstallDir" $path "New"
		[Check]::That(($code -eq 6), "the install folder $path is refused (exit $code)")
	}
	$sddl = "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;$me)"
	$code = & $folderRun "SecureInstallDir" (Join-Path $folders "made\here") "New" @("-Sddl", $sddl)
	$rules = (Get-Acl -LiteralPath (Join-Path $folders "made\here")).Sddl
	[Check]::That(($code -eq 0 -and $rules -match "D:PAI?\(" -and $rules -notmatch ";;;(BU|AU|WD)\)"), "a new install folder inherits nothing ($code $rules $script:said)")
	$code = & $folderRun "SecureInstallDir" $used "New" @("-Sddl", $sddl)
	$rules = (Get-Acl -LiteralPath $used).Sddl
	[Check]::That(($code -eq 6 -and $rules -notmatch "D:PAI?\(" -and (Test-Path -LiteralPath (Join-Path $used "holiday.jpg"))), "a refused folder keeps its files and permissions ($code $rules)")

	# What a stranger owns is refused; the user of this test stands in for the stranger.
	$strangers = Join-Path $work "strangers.ps1"
	Set-Content -LiteralPath $strangers -Value @'
param([string]$Setup, [string]$Folder)
$ast = [Management.Automation.Language.Parser]::ParseFile($Setup, [ref]$null, [ref]$null)
$classes = $ast.FindAll({ param($node) $node -is [Management.Automation.Language.TypeDefinitionAst] -and $node.Name -in @("Refusal", "Folder") }, $true)
& ([scriptblock]::Create("param([string]`$at)`n" + ($classes.Extent.Text -join "`n") + @"

foreach (`$state in @("New", "Unfinished", "Installed")) {
	try { [Folder]::Check(`$at, `$state, @("S-1-5-32-546")); Write-Host "ACCEPTED" } catch { Write-Host "REFUSED `$(`$_.Exception.GetType().Name) `$(`$_.Exception.Message)" }
}
"@)) $Folder
'@
	$answer = & powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $strangers -Setup $setupScript -Folder (Join-Path $folders "empty") 2>&1 | Out-String
	[Check]::That(([regex]::Matches($answer, "REFUSED Refusal .*is owned by S-1-").Count -eq 3 -and $answer -notmatch "ACCEPTED"), "an install folder another user made is refused ($($answer.Trim()))")
	[Check]::Throws({ [Platform]::AssertTrusted((Join-Path $used "holiday.jpg"), @("S-1-5-32-546")) }, "is owned by S-1-.*setowner \*S-1-5-32-544", "install.ps1 refuses a file of another user and says how to go on")
	[Check]::Throws({ [Platform]::AssertTrusted((Join-Path $folders "junction"), [Platform]::TrustedOwners("server")) }, "is a link", "install.ps1 refuses a link")
	[Platform]::AssertTrusted((Join-Path $folders "missing"), @())
	[Platform]::AssertTrusted((Join-Path $used "holiday.jpg"), [Platform]::TrustedOwners("server"))
	[Check]::That($true, "install.ps1 accepts a missing file and one of the administrator who runs it")

	# A first server install asks its question before the folder and the configuration exist. An
	# upgrade of Woven prepares the folder for updates. Programs are a stand-in that names its
	# arguments; the folder permissions also let this account in, which is not elevated.
	$stepSource = Join-Path $work "step.cs"
	$step = Join-Path $work "step.exe"
	Set-Content -LiteralPath $stepSource -Value @'
using System;
class Step {
	static int Main(string[] args) {
		string line = string.Join(" ", args);
		Console.WriteLine("RAN " + line + " CONFIG " + System.IO.File.Exists(Environment.GetEnvironmentVariable("ProgramData") + "\\Gameweaver\\server.toml"));
		return line == Environment.GetEnvironmentVariable("GW_TEST_FAIL_STEP") ? 1 : 0;
	}
}
'@
	$null = & "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo "/out:$step" $stepSource
	$loose = Join-Path $work "loose-install.ps1"
	$text = [IO.File]::ReadAllText($install)
	$rootRule = '(A;;0x1200a9;;;$sid)"'
	# Set-Acl sets every section, which needs a right of administrators.
	$allSections = '$acl.SetSecurityDescriptorSddlForm($sddl)'
	$setAcl = 'Set-Acl -LiteralPath $path -AclObject $acl'
	if (-not $text.Contains("O:BAD:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)$rootRule") -or -not $text.Contains($allSections) -or -not $text.Contains($setAcl)) {
		throw "install.ps1 no longer holds the permissions the test replaces"
	}
	$text = $text.Replace($allSections, '$acl.SetSecurityDescriptorSddlForm($sddl, [Security.AccessControl.AccessControlSections]::Access)')
	$text = $text.Replace($setAcl, 'if ($global:PSVersionTable.PSEdition -eq "Core") { ([type]"System.IO.FileSystemAclExtensions").GetMethod("SetAccessControl", [type[]]@([IO.DirectoryInfo], [Security.AccessControl.DirectorySecurity])).Invoke($null, @($item.PSObject.BaseObject, $acl.PSObject.BaseObject)) } else { $item.SetAccessControl($acl) }')
	[IO.File]::WriteAllText($loose, $text.Replace("O:BAD:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)$rootRule", "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;$me)`""))
	$order = Join-Path $work "order.ps1"
	Set-Content -LiteralPath $order -Value @'
param([string]$Install, [string]$Step, [string]$Data)
$env:ProgramData = $Data
$root = Join-Path $Data "Gameweaver"
. $Install -Component server
function New-Deployer([bool]$installed) {
	$deployer = [pscustomobject]@{ Exe = $Step; ServiceName = "GwTest"; Installed = $installed }
	foreach ($name in @("EnsureInstallDir", "WriteInstallKind", "StopService", "CopyRelease", "ReplaceBundle", "RegisterHelper")) {
		$deployer | Add-Member -MemberType ScriptMethod -Name $name -Value { }
	}
	$deployer | Add-Member -MemberType ScriptMethod -Name Exists -Value { $this.Installed }
	$deployer | Add-Member -MemberType ScriptMethod -Name InstallHelper -Value { "helper.exe" }
	return $deployer
}
function Confirm-Action { Write-Host "ASKED FOLDER $(Test-Path -LiteralPath $root)"; return $false }
Install-Server -Deployer (New-Deployer $false) -Stage "." -Version "1.2.3"
Write-Host "RULES $((Get-Acl -LiteralPath $root).Sddl)"
Set-Content -LiteralPath (Join-Path $root "server.toml") -Value "# kept"
Install-Server -Deployer (New-Deployer $false) -Stage "." -Version "1.2.3"
Write-Host "KEPT $(Get-Content -LiteralPath (Join-Path $root "server.toml"))"
Write-Host "WOVEN"
Install-Woven -Deployer (New-Deployer $true) -Stage "." -Version "1.2.3"
$env:GW_TEST_FAIL_STEP = "service prepare-updates"
Install-Woven -Deployer (New-Deployer $true) -Stage "." -Version "1.2.3"
Write-Host "END"
'@
	$shells = @("powershell.exe")
	if (Get-Command pwsh.exe -ErrorAction SilentlyContinue) {
		$shells += "pwsh.exe"
	}
	foreach ($name in $shells) {
		$data = Join-Path $work "data-$name"
		New-Item -ItemType Directory -Path $data | Out-Null
		$answer = (& $name -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $order -Install $loose -Step $step -Data $data 2>&1 | Out-String) -replace "\s+", " "
		[Check]::That(($answer -match "ASKED FOLDER False.*RAN service install --helper helper.exe CONFIG True.*RULES \S*D:PAI?\("), "${name}: the server folder and its configuration are made after the question and locked ($answer)")
		[Check]::That(($answer -match "KEPT # kept"), "${name}: an existing configuration is kept")
		[Check]::That(($answer -match "WOVEN.*RAN service prepare-updates.*RAN service start.*RAN service prepare-updates.*WARNING: the folder for updates.*RAN service start.*END"), "${name}: an upgrade of Woven prepares the update folder and goes on when that fails")
	}

	# A key the setup program left behind must not keep a zip install from naming its kind.
	$kindDir = Join-Path $work "kind"
	New-Item -ItemType Directory -Path $kindDir | Out-Null
	[Check]::That((-not [Deployer]::IsSetupInstall("") -and -not [Deployer]::IsSetupInstall($kindDir)), "an install without its kind is not one of the setup")
	Set-Content -LiteralPath (Join-Path $kindDir "install-kind") -Value "nsis"
	[Check]::That([Deployer]::IsSetupInstall($kindDir), "an install with its kind is one of the setup")

	$registryProbe = Join-Path $work "registry-probe.ps1"
	Set-Content -LiteralPath $registryProbe -Value @'
param([string]$Uninstall, [string]$Name)
$ast = [Management.Automation.Language.Parser]::ParseFile($Uninstall, [ref]$null, [ref]$null)
$classes = $ast.FindAll({ param($node) $node -is [Management.Automation.Language.TypeDefinitionAst] }, $true)
& ([scriptblock]::Create("param([string]`$name)`n" + ($classes.Extent.Text -join "`n") + @"

`$layout = [Layout]::new("woven")
`$cleaner = [Cleaner]::new(`$layout)
`$apps = "Microsoft\Windows\CurrentVersion\Uninstall"
foreach (`$case in @(@("InstallDir", `$layout.InstallDir), @("Unfinished", `$layout.InstallDir), @("InstallDir", "D:\Games\Woven"), @("", ""))) {
	`$software = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey(`$name)
	try {
		if (`$case[0]) {
			`$software.CreateSubKey("Gameweaver\Woven").SetValue(`$case[0], `$case[1])
			`$software.CreateSubKey("`$apps\GameweaverWoven").SetValue("DisplayName", "x")
		}
		`$software.CreateSubKey("`$apps\GameweaverServer").SetValue("DisplayName", "x")
		`$other = `$cleaner.RemoveSetupKeys(`$software)
		`$left = @("Gameweaver", "`$apps\GameweaverWoven", "`$apps\GameweaverServer" | Where-Object { `$null -ne `$software.OpenSubKey(`$_) }).Count
		Write-Host "CASE '`$other' `$left"
	} finally {
		`$software.Dispose()
		[Microsoft.Win32.Registry]::CurrentUser.DeleteSubKeyTree(`$name, `$false)
	}
}
"@)) $Name
'@
	$answer = (& powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $registryProbe -Uninstall (Join-Path $root "packaging\windows\uninstall.ps1") -Name "Software\GameweaverTest-$([Guid]::NewGuid().ToString("N"))" 2>&1 | Out-String) -replace "\s+", " "
	[Check]::That(($answer.Trim() -ceq "CASE '' 1 CASE '' 1 CASE 'D:\Games\Woven' 3 CASE '' 1"), "uninstall.ps1 removes the keys of its own folder only ($($answer.Trim()))")

	[Check]::That(((Get-FailureHint -Upgrade $false) -match "run the same command again"), "a failed install says that it can be run again")
	[Check]::That(((Get-FailureHint -Upgrade $true) -match "service GameweaverServer may be stopped"), "a failed upgrade says that the service may be stopped")

	# The install test changes the machine it runs on, so it must refuse here. Without the switch it
	# does so for every account.
	$installTest = Join-Path $root "scripts\ci\test-windows-install.ps1"
	$refused = & powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $installTest 2>&1 | Out-String
	[Check]::That(($LASTEXITCODE -eq 2 -and $refused -match "-ThrowawayMachine is missing"), "the install test refuses to run without -ThrowawayMachine")
	$guard = Join-Path $work "guard.ps1"
	Set-Content -LiteralPath $guard -Value @'
param([string]$InstallTest)
. $InstallTest
foreach ($case in @(@($true, $true, $false, @()), @($true, $false, $false, @()), @($true, $true, $true, @()), @($true, $true, $false, @("service X")))) {
	Write-Host "REASONS $(@([Machine]::Refusals($case[0], $case[1], $case[2], $case[3])).Count)"
}
'@
	$reasons = (& powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $guard -InstallTest $installTest 2>&1 | Out-String) -replace "\s+", " "
	[Check]::That(($reasons.Trim() -ceq "REASONS 0 REASONS 1 REASONS 1 REASONS 1"), "the install test refuses without elevation, in a pipeline and next to an install ($($reasons.Trim()))")

	$registry = [Stamp]::Registry
	$package_ = [Stamp]::Package
	[Stamp]::Package = "gameweaver"
	[Check]::That(([Stamp]::Url("https://registry.example.test/packages/generic", "1.2.3", "a.zip") -ceq "https://registry.example.test/packages/generic/gameweaver/1.2.3/a.zip"), "a registry base takes the package and version segments")
	[Check]::That(([Stamp]::Url("https://github.example.test/owner/repo/releases/download/", "1.2.3", "a.zip") -ceq "https://github.example.test/owner/repo/releases/download/v1.2.3/a.zip"), "a release download base takes the v<version> segment")
	[Stamp]::Registry = "https://one.example.test"
	foreach ($none in @("", "@FALLBACK@")) {
		[Stamp]::Fallback = $none
		[Check]::That((@([Stamp]::Bases()) -join " ") -ceq "https://one.example.test", "'$none' stamps no fallback")
	}
	[Stamp]::Fallback = "https://two.example.test"
	[Check]::That((@([Stamp]::Bases()) -join " ") -ceq "https://one.example.test https://two.example.test", "a stamped fallback comes second")
	[Stamp]::Fallback = "@FALLBACK@"
	[Stamp]::Registry = $registry
	[Stamp]::Package = $package_

	# The public client must leave redirects to DownloadPublic.
	$plain = [Native]::PlainClient()
	$flags = [Reflection.BindingFlags]"Instance, NonPublic"
	$field = @("handler", "_handler") | ForEach-Object { [Net.Http.HttpMessageInvoker].GetField($_, $flags) } | Where-Object { $_ } | Select-Object -First 1
	[Check]::That((-not $field.GetValue($plain).AllowAutoRedirect), "the public client does not follow redirects itself")
	[Check]::Throws({ [Native]::DownloadPublic($plain, "http://127.0.0.1:9/a", (Join-Path $work "plain.bin"), 1MB) }, "not https", "an http download address is refused")

	Add-Type -AssemblyName System.IO.Compression.FileSystem
	$evil = Join-Path $work "evil.zip"
	$archive = [IO.Compression.ZipFile]::Open($evil, "Create")
	$entry = $archive.CreateEntry("..\escaped.txt")
	$writer = New-Object IO.StreamWriter($entry.Open())
	$writer.Write("x")
	$writer.Dispose()
	$archive.Dispose()
	[Check]::Throws({ [Native]::Extract($evil, (Join-Path $work "out")) }, "outside its folder", "a zip entry outside the folder is refused")
	[Check]::That((-not (Test-Path (Join-Path $work "escaped.txt"))), "nothing was written outside the folder")

	$manifest = [pscustomobject]@{ artifacts = [pscustomobject]@{ "woven-zip-x" = [pscustomobject]@{ url = "a.zip"; sha256 = ("a" * 64); size = 3 }; "bad" = [pscustomobject]@{ url = "../a.zip"; sha256 = ("a" * 64); size = 3 } } }
	[Check]::That(([Manifest]::Entry($manifest, "woven-zip-x").url -eq "a.zip"), "a listed entry is returned")
	[Check]::Throws({ [Manifest]::Entry($manifest, "bad") }, "malformed", "an entry with a path in its file name is refused")
	[Check]::Throws({ [Manifest]::Entry($manifest, "missing") }, "lists no", "an unlisted key is refused")
	$file = Join-Path $work "a.zip"
	Set-Content -LiteralPath $file -Value "abc" -NoNewline
	[Check]::Throws({ [Manifest]::CheckFile([Manifest]::Entry($manifest, "woven-zip-x"), $file) }, "does not match", "a file with another hash is refused")

	# The NSIS setup gets the verified listing for its rollback seed, and only when both files exist.
	$listing = Join-Path $work "seed dir"
	New-Item -ItemType Directory -Path $listing | Out-Null
	$listingManifest = Join-Path $listing "woven-bundle.json"
	$listingSignature = Join-Path $listing "woven-bundle.json.minisig2"
	Set-Content -LiteralPath $listingManifest -Value "{}"
	Set-Content -LiteralPath $listingSignature -Value "sig"
	[Check]::That(((Get-NsisArguments -Manifest "" -Signature "") -eq "/S"), "the setup gets no seed switches without a verified listing")
	[Check]::That(((Get-NsisArguments -Manifest $listingManifest -Signature (Join-Path $listing "missing.minisig2")) -eq "/S"), "the setup gets no seed switches when the signature is missing")
	[Check]::That(((Get-NsisArguments -Manifest $listingManifest -Signature $listingSignature) -ceq ("/S /SEEDMANIFEST=`"$listingManifest`" /SEEDSIG=`"$listingSignature`"")), "the setup gets the quoted manifest and signature")
	$stub = Join-Path $work "stub setup.cmd"
	$recorded = Join-Path $work "recorded.txt"
	Set-Content -LiteralPath $stub -Value @("@echo off", "echo %*> `"$recorded`"", "exit /b 0")
	Install-NsisSetup -Path $stub -Manifest $listingManifest -Signature $listingSignature
	[Check]::That(((Get-Content -LiteralPath $recorded -Raw).Trim() -ceq ("/S /SEEDMANIFEST=`"$listingManifest`" /SEEDSIG=`"$listingSignature`"")), "the setup process receives the seed switches")
	[Check]::Throws({ Get-NsisArguments -Manifest "$listingManifest`"x" -Signature $listingSignature }, "quote", "a path with a quote is refused")

	# package-zip.ps1 against a fake release layout.
	$bin = Join-Path $work "bin"
	$verify = Join-Path $work "verify"
	$bundle = Join-Path $work "bundle"
	$out = Join-Path $work "dist"
	foreach ($dir in @($bin, $verify, $bundle)) { New-Item -ItemType Directory -Path $dir | Out-Null }
	foreach ($name in @("gw-server.exe", "gw-woven.exe", "gw-shim.exe", "gw-update-helper.exe")) { Set-Content -LiteralPath (Join-Path $bin $name) -Value "fake $name" }
	Set-Content -LiteralPath (Join-Path $verify "gw-verify-x86_64-pc-windows-msvc.exe") -Value "checker x64"
	Set-Content -LiteralPath (Join-Path $verify "gw-verify-aarch64-pc-windows-msvc.exe") -Value "checker arm64"
	$licenses = Join-Path $work "THIRD_PARTY_LICENSES.md"
	Set-Content -LiteralPath $licenses -Value "stand-in third-party license inventory"
	Set-Content -LiteralPath (Join-Path $bundle "woven.zip") -Value "woven"
	$listed = @{ artifacts = @{ "woven-zip-x86_64-pc-windows-msvc" = @{ url = "woven.zip"; sha256 = ([Platform]::Sha256((Join-Path $bundle "woven.zip"))); size = (Get-Item (Join-Path $bundle "woven.zip")).Length } }; scope = "woven-bundle" }
	$listed | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $bundle "woven-bundle.json")
	$package = Join-Path $root "scripts\ci\package-zip.ps1"
	$run = {
		param([string[]]$extra, [hashtable]$environment)
		foreach ($key in $environment.Keys) { Set-Item -Path "Env:$key" -Value $environment[$key] }
		try {
			$null = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $package -Version 1.2.3 -VerifierDir $verify -BinDir $bin -OutDir $out -RegistryUrl "https://registry.example.test/packages/generic" -LicensesFile $licenses @extra 2>&1
			return $LASTEXITCODE
		} finally {
			foreach ($key in $environment.Keys) { Remove-Item -Path "Env:$key" -ErrorAction SilentlyContinue }
		}
	}
	[Check]::That(((& $run @("-Component", "woven", "-Target", "x86_64-pc-windows-msvc") @{}) -eq 0), "the Woven zip builds for x64")
	[Check]::That(((& $run @("-Component", "woven", "-Target", "aarch64-pc-windows-msvc") @{}) -eq 0), "the Woven zip builds for arm64")
	[Check]::That(((& $run @("-Component", "server", "-Target", "x86_64-pc-windows-msvc") @{}) -ne 0), "the server zip without a bundle fails")
	$realLicenses = $licenses
	$licenses = Join-Path $work "missing.md"
	[Check]::That(((& $run @("-Component", "woven", "-Target", "x86_64-pc-windows-msvc") @{}) -ne 0), "a zip without the license inventory fails")
	$licenses = $realLicenses
	[Check]::That(((& $run @("-Component", "server", "-Target", "x86_64-pc-windows-msvc", "-WovenBundle", $bundle) @{}) -eq 0), "the server zip builds with a bundle")
	# Relative paths must resolve against the PowerShell location even when the process directory is elsewhere.
	$elsewhere = Join-Path $work "elsewhere"
	New-Item -ItemType Directory -Path $elsewhere | Out-Null
	$relativeOut = "relative-dist"
	$previousDirectory = [Environment]::CurrentDirectory
	try {
		[Environment]::CurrentDirectory = $elsewhere
		$relativeCommand = "Set-Location -LiteralPath '$work'; & '$package' -Component woven -Target x86_64-pc-windows-msvc -Version 1.2.3 -VerifierDir verify -BinDir bin -OutDir $relativeOut -RegistryUrl https://registry.example.test/packages/generic -LicensesFile THIRD_PARTY_LICENSES.md; exit `$LASTEXITCODE"
		$null = & powershell.exe -NoProfile -ExecutionPolicy Bypass -Command $relativeCommand 2>&1
		[Check]::That(($LASTEXITCODE -eq 0), "the Woven zip builds from relative paths")
	} finally {
		[Environment]::CurrentDirectory = $previousDirectory
	}
	[Check]::That((Test-Path -LiteralPath (Join-Path $work "$relativeOut\gameweaver-woven-1.2.3-x86_64-pc-windows-msvc.zip")), "the zip from relative paths lands under the PowerShell location")
	[Check]::That(((& $run @("-Component", "server", "-Target", "x86_64-pc-windows-msvc", "-WovenBundle", $bundle) @{ REQUIRE_SIGNED_BUNDLE = "1" }) -ne 0), "an unsigned bundle fails when a signed one is required")
	Set-Content -LiteralPath (Join-Path $bundle "woven.zip") -Value "tampered"
	[Check]::That(((& $run @("-Component", "server", "-Target", "x86_64-pc-windows-msvc", "-WovenBundle", $bundle) @{}) -ne 0), "a bundle file that differs from its manifest entry fails")
	Add-Type -AssemblyName System.IO.Compression.FileSystem
	$entries = [IO.Compression.ZipFile]::OpenRead((Join-Path $out "gameweaver-server-1.2.3-x86_64-pc-windows-msvc.zip"))
	$names = @($entries.Entries | ForEach-Object { $_.FullName })
	$entries.Dispose()
	foreach ($expected in @("gw-server.exe", "gw-update-helper.exe", "gw-verify.exe", "install.ps1", "uninstall.ps1", "LICENSE", "THIRD_PARTY_LICENSES.md", "server.example.toml", "woven-bundle/woven-bundle.json", "woven-bundle/woven.zip")) {
		[Check]::That(($names -contains $expected), "the server zip holds $expected")
	}
	function Read-Installer([string]$zipPath) {
		$zip = [IO.Compression.ZipFile]::OpenRead($zipPath)
		try {
			$reader = New-Object IO.StreamReader(($zip.GetEntry("install.ps1")).Open())
			return $reader.ReadToEnd()
		} finally { $zip.Dispose() }
	}
	$x64 = Read-Installer (Join-Path $out "gameweaver-woven-1.2.3-x86_64-pc-windows-msvc.zip")
	$arm = Read-Installer (Join-Path $out "gameweaver-woven-1.2.3-aarch64-pc-windows-msvc.zip")
	[Check]::That(($x64 -ceq $arm), "the x64 and arm64 zips carry the same install script")
	[Check]::That(($x64 -match '"1\.2\.3" # stamp:version'), "the version is stamped")
	[Check]::That(($x64 -match ('"' + [Platform]::Sha256((Join-Path $verify "gw-verify-aarch64-pc-windows-msvc.exe")) + ':\d+" # stamp:verifier-aarch64')), "the arm64 checker hash is stamped")
	[Check]::That(($x64 -match '"https://registry.example.test/packages/generic" # stamp:registry'), "the registry is stamped")
	[Check]::That(($x64 -notmatch '"@[A-Z_0-9]+@" # stamp:(?!registry)'), "every other marked line is stamped")
	[Check]::That(($x64 -cmatch '"" # stamp:fallback'), "a zip for an explicit address has no fallback")

	# GW_DOWNLOAD_BASE stamps release packages that are given no registry address.
	$base = "https://github.example.test/owner/repo/releases/download"
	$fallbackBase = "https://registry.example.test/api/v4/projects/7/packages/generic"
	$build = {
		param([string]$packageName, [string]$downloadBase, [string]$registryBase = "$fallbackBase/")
		$env:GW_DOWNLOAD_BASE = $downloadBase
		$env:GW_REGISTRY_BASE = $registryBase
		$previousPreference = $ErrorActionPreference
		$ErrorActionPreference = "Continue"
		try {
			$null = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $package -Component woven -Target x86_64-pc-windows-msvc -Version 1.2.4 -Package $packageName -VerifierDir $verify -BinDir $bin -OutDir $out -LicensesFile $licenses 2>&1
			return $LASTEXITCODE
		} finally {
			$ErrorActionPreference = $previousPreference
			Remove-Item -Path "Env:GW_DOWNLOAD_BASE"
			Remove-Item -Path "Env:GW_REGISTRY_BASE" -ErrorAction SilentlyContinue
		}
	}
	$built = Join-Path $out "gameweaver-woven-1.2.4-x86_64-pc-windows-msvc.zip"
	[Check]::That(((& $build "gameweaver" "$base/") -eq 0), "a release zip builds with a download base")
	[Check]::That(((Read-Installer $built) -cmatch ('"' + [regex]::Escape($base) + '" # stamp:registry')), "a release zip is stamped with the download base")
	[Check]::That(((Read-Installer $built) -cmatch ('"' + [regex]::Escape($fallbackBase) + '" # stamp:fallback')), "a release zip is stamped with the registry as the fallback")
	[Check]::That(((& $build "gameweaver-dev" $base) -eq 0), "a snapshot zip builds with a download base set")
	[Check]::That(((Read-Installer $built) -notmatch [regex]::Escape($base)), "a snapshot zip does not take the download base")
	[Check]::That(((Read-Installer $built) -cmatch '"" # stamp:fallback'), "a snapshot zip has no fallback")
	foreach ($bad in @($base, "$base/", "http://registry.example.test/generic", "https://user@registry.example.test/generic")) {
		[Check]::That(((& $build "gameweaver" $base $bad) -ne 0), "a release zip with the fallback $bad is refused")
	}
	[Check]::That(((& $build "gameweaver" "http://github.example.test/owner/repo/releases/download") -ne 0), "an http download base is refused")
	[Check]::That(((& $build "gameweaver" "https://github.example.test/owner/repo/releases") -ne 0), "a download base that is not a release download URL is refused")

	# The stamped script accepts only the checker whose hash and size it carries.
	$stamped = Join-Path $work "stamped\install.ps1"
	New-Item -ItemType Directory -Path (Split-Path $stamped) | Out-Null
	[IO.File]::WriteAllText($stamped, $x64)
	$checkerCopy = Join-Path $work "stamped\gw-verify.exe"
	Copy-Item (Join-Path $verify "gw-verify-x86_64-pc-windows-msvc.exe") $checkerCopy
	$fake = Join-Path $work "stamped\fake.exe"
	Set-Content -LiteralPath $fake -Value "checker x6!"
	$probe = Join-Path $work "probe.ps1"
	Set-Content -LiteralPath $probe -Value @(
		'param([string]$Script, [string]$Good, [string]$Bad, [string]$Work)',
		'. $Script -Component woven',
		'$private = Join-Path $Work "private"',
		'New-Item -ItemType Directory -Path $private | Out-Null',
		'$target = "x86_64-pc-windows-msvc"',
		'if ([Platform]::Target() -ne $target) { "skip"; exit 0 }',
		'$accepted = [CheckerResolver]::new($private, $Work, $Good, "").Resolve($false)',
		'"accepted:" + $accepted.Kind',
		'try { [void][CheckerResolver]::new($private, $Work, $Bad, "").Resolve($false); "bad:accepted" } catch { "bad:refused" }'
	)
	$answer = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $probe -Script $stamped -Good $checkerCopy -Bad $fake -Work (Join-Path $work "stamped") 2>&1
	if ($answer -contains "skip") {
		Write-Host "SKIP the checker hash probe is for x64 hosts"
	} else {
		[Check]::That(($answer -contains "accepted:gw-verify"), "a checker with the stamped hash and size is accepted")
		[Check]::That(($answer -contains "bad:refused"), "a checker with another hash is refused")
	}

	foreach ($case in @(@("10.0.17763", $false), @("10.0.19045", $false), @("10.0.20348", $true), @("10.0.22000", $true))) {
		[Check]::That(([Platform]::HasTls13([Version]$case[0]) -eq $case[1]), "Windows $($case[0]) has TLS 1.3 in Schannel: $($case[1])")
	}

	# Arguments are refused before the token is asked and before anything is downloaded.
	$runs = [InstallRun]::new($install, (Join-Path $work "runs"))
	$url = "https://localhost:1"
	$pin = "0" * 64
	$refusals = @(
			@(@{ Component = "woven"; Enroll = $url; Server = $url; CaSha256 = $pin }, "-Enroll and -Server cannot be used together"),
			@(@{ Component = "woven"; Enroll = $url; NoEnroll = $true; CaSha256 = $pin }, "-Enroll and -NoEnroll cannot be used together"),
			@(@{ Component = "server"; Enroll = $url; CaSha256 = $pin }, "-Enroll is for the woven component"),
			@(@{ Component = "woven"; Enroll = $url }, "-Enroll needs -CaSha256"),
			@(@{ Component = "woven"; Enroll = "http://localhost:1"; CaSha256 = $pin }, "-Enroll must look like https://host:port"),
			@(@{ Component = "woven"; Enroll = "$url/path"; CaSha256 = $pin }, "-Enroll must look like https://host:port"),
			@(@{ Component = "woven"; RegistryBase = "http://registry.example.test" }, "the registry address must start with https://"),
			@(@{ Component = "woven"; RegistryBase = "https://user@registry.example.test" }, "the registry address has unexpected characters or credentials"))
	$answers = @($runs.Invoke(@($refusals | ForEach-Object { $_[0] }), "") -split "CASE " | Select-Object -Skip 1)
	[Check]::That(($answers.Count -eq $refusals.Count), "every refused run answered ($($answers.Count))")
	for ($i = 0; $i -lt [Math]::Min($answers.Count, $refusals.Count); $i++) {
		[Check]::That(($answers[$i].Contains("FAILURE: $($refusals[$i][1])") -and $answers[$i] -notmatch "TRACE"), "refused: $($refusals[$i][1]) ($($answers[$i]))")
	}
	$answer = $runs.Invoke(@{ Component = "woven"; Enroll = $url; CaSha256 = $pin }, "")
	[Check]::That(($answer.Contains("FAILURE: no terminal for the token prompt; set GW_ENROLL_TOKEN") -and $answer -notmatch "TRACE|certificate"), "-Enroll asks for the token before the pin check and the download ($answer)")
	$answer = $runs.Invoke(@{ Component = "woven"; Enroll = $url; CaSha256 = $pin }, "short")
	[Check]::That(($answer.Contains("is not 64 hexadecimal characters") -and $answer -notmatch "TRACE"), "a malformed token stops before the download ($answer)")
	$answer = $runs.Invoke(@{ Component = "woven"; RegistryBase = "https://registry.example.test/generic" }, "")
	[Check]::That(($answer.Contains("TRACE download from https://registry.example.test/generic fallback ''") -and $answer.Contains("enroll --server <server> --ca-sha256 <fingerprint>") -and $answer -notmatch "--token" -and -not (Test-Path -LiteralPath $runs.Record)), "-RegistryBase is the only source, and the next step names no token ($answer)")

	# Git's usr\bin openssl first: a native Windows build reads the canned responses below in text
	# mode and sends them with bare line feeds, which .NET refuses.
	$git = Join-Path $env:ProgramFiles "Git\usr\bin\openssl.exe"
	$openssl = if (Test-Path $git) { Get-Item $git } else { Get-Command openssl.exe -ErrorAction SilentlyContinue }
	if ($openssl) {
		$exe = if ($openssl -is [Management.Automation.ApplicationInfo]) { $openssl.Source } else { $openssl.FullName }
		$pki = Join-Path $work "pki"
		New-Item -ItemType Directory -Path $pki | Out-Null
		$ErrorActionPreference = "Continue"
		$at = { param([string]$name) Join-Path $pki $name }
		& $exe req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout (& $at ca.key) -out (& $at ca.pem) -days 2 -subj "/CN=Test CA" -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=keyCertSign" 2>$null
		& $exe req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout (& $at leaf.key) -out (& $at leaf.csr) -subj "/CN=localhost" 2>$null
		Set-Content -LiteralPath (& $at ext.cnf) -Value "subjectAltName=DNS:localhost`nbasicConstraints=CA:FALSE"
		& $exe x509 -req -in (& $at leaf.csr) -CA (& $at ca.pem) -CAkey (& $at ca.key) -CAcreateserial -out (& $at leaf.pem) -days 2 -extfile (& $at ext.cnf) 2>$null
		# cmd.exe pipes the raw DER bytes; a PowerShell pipeline would re-encode them.
		$line = cmd.exe /c "`"$exe`" x509 -in `"$(& $at ca.pem)`" -pubkey -noout | `"$exe`" pkey -pubin -outform der | `"$exe`" dgst -sha256 -hex"
		$expected = ($line -replace "^.*= ", "").Trim()
		$der = [Convert]::FromBase64String(((Get-Content (& $at ca.pem)) -notmatch "-----" -join ""))
		[Check]::That(([Native]::SpkiSha256($der) -eq $expected), "the public key hash matches openssl")
		$port = 18000 + (Get-Random -Maximum 1000)
		$info = New-Object Diagnostics.ProcessStartInfo
		$info.FileName = $exe
		$info.Arguments = "s_server -accept $port -cert `"$(& $at leaf.pem)`" -key `"$(& $at leaf.key)`" -cert_chain `"$(& $at ca.pem)`" -tls1_3 -www -quiet"
		$info.UseShellExecute = $false
		$info.CreateNoWindow = $true
		$info.RedirectStandardError = $true
		$info.RedirectStandardOutput = $true
		$listener = [Diagnostics.Process]::Start($info)
		try {
			Start-Sleep -Milliseconds 800
			$good = [Native]::PinnedClient($expected)
			$other = [Native]::PinnedClient(("0" * 64))
			$out = Join-Path $work "answer.txt"
			$status = 0
			$connected = $true
			try {
				$status = [Native]::Download($good, "https://localhost:$port/", $out, 1MB, "")
			} catch {
				$connected = $false
				Write-Host "NOTE the pinned client could not connect: $($_.Exception.GetBaseException().Message)"
			}
			[Check]::That($connected -and $status -eq 200, "the client reaches a TLS 1.3 server whose CA matches the pin")
			$refused = $false
			try { [void][Native]::Download($other, "https://localhost:$port/", (Join-Path $work "x.txt"), 1MB, "") } catch { $refused = $true }
			[Check]::That($refused, "a different pin is refused")
			$mismatch = $false
			try { [void][Native]::Download($good, "https://127.0.0.1:$port/", (Join-Path $work "y.txt"), 1MB, "") } catch { $mismatch = $true }
			[Check]::That($mismatch, "a host name that is not in the certificate is refused")

			# Installing with -Enroll: token, pin check, download, install, enrollment.
			if ([Platform]::HasTls13([Environment]::OSVersion.Version)) {
				$token = "ab" * 32
				$enrollArgs = @{ Component = "woven"; Enroll = "https://localhost:$port"; CaSha256 = $expected.ToUpperInvariant(); Yes = $true }
				$answer = $runs.Invoke($enrollArgs, $token)
				[Check]::That(($answer -match "against the pin.*TRACE download.*TRACE install.*Enrolling this host" -and $answer -notmatch "FAILURE"), "-Enroll checks the pin, installs from the release and enrolls ($answer)")
				$recorded = if (Test-Path -LiteralPath $runs.Record) { @(Get-Content -LiteralPath $runs.Record) } else { @("", "") }
				[Check]::That(($recorded[0] -ceq "enroll --server https://localhost:$port --ca-sha256 $expected --token-file -" -and $recorded[1] -ceq $token), "the token goes to gw-woven on standard input only ($($recorded[0]))")
				[Check]::That(($answer -notmatch $token), "the token is not in the output")

				$env:GW_TEST_FAIL = "1"
				try { $answer = $runs.Invoke($enrollArgs, $token) } finally { Remove-Item -Path Env:GW_TEST_FAIL }
				[Check]::That(($answer -match "Woven is installed but not enrolled.*Retry only the enrollment with: .*gw-woven\.exe`" enroll --server https://localhost:$port --ca-sha256 $expected" -and $answer -notmatch $token), "a failed enrollment says how to retry it ($answer)")

				$enrollArgs.CaSha256 = "0" * 64
				$answer = $runs.Invoke($enrollArgs, $token)
				[Check]::That(($answer.Contains("did not present a certificate authority matching -CaSha256") -and $answer -notmatch "TRACE|$token" -and -not (Test-Path -LiteralPath $runs.Record)), "a wrong pin stops before the download ($answer)")
				$enrollArgs.CaSha256 = $expected
				$enrollArgs.Enroll = "https://localhost:1"
				$answer = $runs.Invoke($enrollArgs, $token)
				[Check]::That(($answer.Contains("cannot read a certificate chain from localhost:1; the token was not sent") -and $answer -notmatch "TRACE"), "an unreachable server stops before the download ($answer)")
			} else {
				Write-Host "SKIP -Enroll against a TLS server needs TLS 1.3 in Schannel"
			}
		} finally {
			if (-not $listener.HasExited) { $listener.Kill() }
			$listener.Dispose()
		}

		# Canned responses; -HTTP sends each file as it is.
		$hops = Join-Path $work "redirects"
		New-Item -ItemType Directory -Path (Join-Path $hops "woven\v1\install\files") | Out-Null
		$redirectPort = $port + 1000
		$url = "https://localhost:$redirectPort"
		$respond = { param([string]$name, [string]$text) [IO.File]::WriteAllText((Join-Path $hops $name), $text) }
		$redirect = { param([string]$name, [string]$location) & $respond $name "HTTP/1.0 302 Found`r`nLocation: $location`r`n`r`n" }
		& $respond "ok" "HTTP/1.0 200 OK`r`n`r`npayload"
		& $redirect "hop-1" "$url/ok"
		foreach ($n in 2..6) { & $redirect "hop-$n" "$url/hop-$($n - 1)" }
		& $redirect "relative" "ok"
		& $redirect "to-http" "http://localhost:$redirectPort/ok"
		& $redirect "woven\v1\install\files\moved" "$url/ok"
		$info.Arguments = "s_server -accept $redirectPort -cert `"$(& $at leaf.pem)`" -key `"$(& $at leaf.key)`" -cert_chain `"$(& $at ca.pem)`" -tls1_3 -HTTP -quiet"
		$info.WorkingDirectory = $hops
		$listener = [Diagnostics.Process]::Start($info)
		try {
			Start-Sleep -Milliseconds 800
			$client = [Native]::PinnedClient($expected)
			$get = {
				param([string]$name, [int64]$limit)
				$target = Join-Path $work "got-$name"
				Remove-Item -LiteralPath $target -ErrorAction SilentlyContinue
				$status = [Native]::DownloadPublic($client, "$url/$name", $target, $limit)
				return "$status $(Get-Content -LiteralPath $target -Raw)"
			}
			foreach ($case in @(@("hop-1", "a redirect is followed"), @("relative", "a relative redirect is followed"), @("hop-5", "five redirects are followed"))) {
				$answer = try { & $get $case[0] 1MB } catch { $_.Exception.Message }
				[Check]::That(($answer -ceq "200 payload"), "$($case[1]) ($answer)")
			}
			[Check]::Throws({ & $get "hop-6" 1MB }, "more than 5 times", "a sixth redirect is refused")
			[Check]::Throws({ & $get "to-http" 1MB }, "not https", "a redirect to http is refused")
			[Check]::Throws({ & $get "hop-1" 3 }, "larger than", "the size limit holds after a redirect")

			$unfollowed = Join-Path $work "unfollowed"
			$status = [Native]::Download($client, "$url/hop-1", $unfollowed, 1MB, "token")
			[Check]::That(($status -eq 302 -and -not (Test-Path -LiteralPath $unfollowed)), "the pinned client follows no redirect ($status)")
			$session = [ServerSession]::new($url, $expected, "token")
			[Check]::Throws({ $session.Fetch("moved", (Join-Path $work "moved"), 1MB) }, "HTTP 302", "a server download refuses a redirect")
			[Check]::Throws({ [Native]::TryDownloadPublic($client, "$url/ok", (Join-Path $work "no-such-dir\file"), 1MB) }, "no-such-dir|Could not find", "a file that cannot be written is not a host without an answer")
		} finally {
			if (-not $listener.HasExited) { $listener.Kill() }
			$listener.Dispose()
		}
		# The fallback to the second download address.
		$source = Join-Path $work "checker.cs"
		$checkerExe = Join-Path $work "checker.exe"
		Set-Content -LiteralPath $source -Value @'
using System;
using System.IO;
using System.Security.Cryptography;
class Checker {
	static int Main(string[] args) {
		if (args.Length != 3 || args[0] != "verify") {
			return 2;
		}
		byte[] digest = SHA256.Create().ComputeHash(File.ReadAllBytes(args[1]));
		return BitConverter.ToString(digest).Replace("-", "").ToLowerInvariant() == File.ReadAllText(args[2]).Trim() ? 0 : 1;
	}
}
'@
		$null = & "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo "/out:$checkerExe" $source
		$net = [ReleaseNet]::new((Join-Path $work "net"), $checkerExe)
		$net.Reset()
		$checkerStamp = "$([Platform]::Sha256($checkerExe)):$((Get-Item -LiteralPath $checkerExe).Length)"
		[Stamp]::Version = "1.2.3"
		[Stamp]::Package = "gameweaver"
		[Stamp]::VerifierX64 = $checkerStamp
		[Stamp]::VerifierArm64 = $checkerStamp
		[Stamp]::KeyCurrent = "RWTESTKEY"
		$firstPort = $port + 1001
		$secondPort = $port + 1002
		$first = "https://localhost:$firstPort/gh/releases/download"
		$second = "https://localhost:$secondPort/gl"
		$servers = @()
		foreach ($listen in @($firstPort, $secondPort)) {
			$info.Arguments = "s_server -accept $listen -cert `"$(& $at leaf.pem)`" -key `"$(& $at leaf.key)`" -cert_chain `"$(& $at ca.pem)`" -tls1_3 -HTTP -quiet"
			$info.WorkingDirectory = $net.Root
			$servers += [Diagnostics.Process]::Start($info)
		}
		$silent = New-Object Net.Sockets.TcpListener([Net.IPAddress]::Loopback, 0)
		$silent.Start()
		$silentPort = ([Net.IPEndPoint]$silent.LocalEndpoint).Port
		$defaultTimeout = [GwHttp]::IdleTimeout
		try {
			Start-Sleep -Milliseconds 800
			$trusting = [Native]::PinnedClient($expected)
			$script:attempt = 0
			# Sets $script:got to the zip, or $null with the error in $script:failure; $script:said
			# holds the messages and $script:switched whether the fallback was asked.
			$fetch = {
				param([string]$one = $first, [string]$two = $second, [object]$with = $trusting, [string]$minisign = "")
				[Stamp]::Registry = $one
				[Stamp]::Fallback = $two
				$script:attempt++
				$dir = Join-Path $work "attempt-$($script:attempt)"
				New-Item -ItemType Directory -Path $dir | Out-Null
				$resolver = [CheckerResolver]::new($dir, $dir, "", $minisign)
				$script:got = $null
				$script:failure = ""
				$all = @()
				try {
					Get-ReleaseZip -Resolver $resolver -Client $with -Work $dir -Release "1.2.3" -Name ([ReleaseNet]::Name) 6>&1 | ForEach-Object {
						if ($_ -is [Management.Automation.InformationRecord]) { $all += "$_" } else { $script:got = $_ }
						$script:said = $all -join "`n"
					}
				} catch {
					$script:failure = $_.Exception.Message
				}
				$script:switched = Test-Path -LiteralPath (Join-Path $dir "release-1")
			}
			$firstName = "localhost:$firstPort"
			$secondName = "localhost:$secondPort"
			$fromFirst = { $script:got -and $script:got -match "release-0" -and -not $script:switched }
			$fallsBack = {
				param([string]$why, [string]$name)
				$want = "no usable answer from $why; using $secondName instead and downloading every release file again from there"
				[Check]::That(($script:got -match "release-1" -and $script:said.Contains($want)), "$name falls back and says why ($($script:failure)$($script:said))")
			}
			$stops = {
				param([string]$pattern, [string]$name)
				[Check]::That((-not $script:got -and -not $script:switched -and $script:failure -match $pattern), "$name stops without the fallback ($($script:failure))")
			}

			& $fetch
			[Check]::That((& $fromFirst), "a good release comes from the first address ($($script:failure))")

			$body = [Text.Encoding]::ASCII.GetBytes("short")
			$none = [byte[]]@()
			foreach ($case in @(
					@("404 Not Found", $body, "HTTP 404"),
					@("503 Unavailable`r`nContent-Length: 90000000", $body, "HTTP 503"),
					@("302 Found", $none, "HTTP 302"),
					@("200 OK`r`nContent-Length: 100", $body, "the connection broke off"))) {
				$net.Reset()
				$net.Respond("gh", "SHA256SUMS", $case[0], $case[1])
				& $fetch
				& $fallsBack "$firstName (SHA256SUMS: $($case[2]))" "an answer '$($case[0] -replace "\s+", " ")'"
			}
			$net.Reset()
			& $fetch "https://localhost:1/releases/download"
			& $fallsBack "localhost:1 (SHA256SUMS: cannot connect)" "a closed port"
			& $fetch "https://no-such-host.invalid/releases/download"
			& $fallsBack "no-such-host.invalid (SHA256SUMS: the host name cannot be resolved)" "an unknown host"
			[GwHttp]::IdleTimeout = [TimeSpan]::FromSeconds(3)
			& $fetch "https://localhost:$silentPort/releases/download" $second ([Native]::PlainClient())
			# The plain client does not trust the test CA, so reaching the fallback ends there.
			[Check]::That(($script:said.Contains("localhost:$silentPort (SHA256SUMS: timed out)") -and $script:failure -match "from ${secondName}: the certificate of the host is not trusted"), "a silent host times out and the fallback's certificate is checked ($($script:failure) $($script:said))")
			[GwHttp]::IdleTimeout = $defaultTimeout

			# Headers and part of a body, then silence: s_server sends its standard input.
			$stallPort = $port + 1003
			$info.Arguments = "s_server -accept $stallPort -cert `"$(& $at leaf.pem)`" -key `"$(& $at leaf.key)`" -cert_chain `"$(& $at ca.pem)`" -tls1_3 -quiet"
			$info.RedirectStandardInput = $true
			$stall = [Diagnostics.Process]::Start($info)
			try {
				$stall.StandardInput.Write("HTTP/1.0 200 OK`r`nContent-Length: 100`r`n`r`npartial")
				$stall.StandardInput.Flush()
				Start-Sleep -Milliseconds 800
				[GwHttp]::IdleTimeout = [TimeSpan]::FromSeconds(3)
				$waited = [Diagnostics.Stopwatch]::StartNew()
				& $fetch "https://localhost:$stallPort/releases/download"
				& $fallsBack "localhost:$stallPort (SHA256SUMS: timed out)" "a body that stalls"
				[Check]::That(($waited.Elapsed.TotalSeconds -lt 20), "the idle limit ends a stalled body ($([int]$waited.Elapsed.TotalSeconds) s)")
			} finally {
				[GwHttp]::IdleTimeout = $defaultTimeout
				$info.RedirectStandardInput = $false
				if (-not $stall.HasExited) { $stall.Kill() }
				$stall.Dispose()
			}

			$net.Reset()
			$net.Respond("gh", "SHA256SUMS", "302 Found`r`nLocation: http://localhost:$firstPort/x", $none)
			& $fetch
			& $stops "refusing SHA256SUMS from ${firstName}: the download address is not https" "a redirect to http"
			$net.Respond("gh", "SHA256SUMS", "302 Found`r`nLocation: SHA256SUMS", $none)
			& $fetch
			& $stops "redirected more than 5 times" "a redirect loop"
			$net.Reset()
			$net.Respond("gh", "SHA256SUMS.minisig2", "200 OK`r`nContent-Length: 16385", $body)
			& $fetch
			& $stops "larger than the expected 16384 bytes" "a declared size over the limit"
			$net.Publish("gh", "SHA256SUMS.minisig2", (New-Object byte[] 16385))
			& $fetch
			& $stops "larger than the expected 16384 bytes" "a body over the limit"
			$net.Reset()
			& $fetch $first $second ([Native]::PlainClient())
			& $stops "refusing SHA256SUMS from ${firstName}: the certificate of the host is not trusted" "an untrusted certificate"
			$net.Publish("gh", "SHA256SUMS.minisig2", $body)
			& $fetch
			& $stops "signature of SHA256SUMS is not valid" "a bad signature"
			$net.Reset()
			$net.Publish("gh", [ReleaseNet]::Name, $body)
			& $fetch
			& $stops "does not match SHA256SUMS" "a zip with another hash"
			$net.Reset()
			$net.Publish("gh", [ReleaseNet]::CheckerName, $body)
			& $fetch
			& $stops "does not match the checker stamped into this script" "a checker with another hash"
			$net.Publish("gh", [ReleaseNet]::CheckerName, (New-Object byte[] ((Get-Item -LiteralPath $checkerExe).Length + 1)))
			& $fetch
			& $stops "larger than the expected" "a checker over its stamped size"

			# The fallback is checked like the first host, and its files are never mixed with the first's.
			$net.Reset()
			$net.Respond("gh", "SHA256SUMS", "404 Not Found", $body)
			$net.Publish("gl", [ReleaseNet]::Name, $body)
			& $fetch
			[Check]::That((-not $script:got -and $script:failure -match "does not match SHA256SUMS"), "a zip with another hash on the fallback stops ($($script:failure))")
			$net.Reset()
			$net.Release("gl", "another build of the release")
			$net.Respond("gh", [ReleaseNet]::Name, "200 OK`r`nContent-Length: 100", $body)
			& $fetch
			& $fallsBack "$firstName ($([ReleaseNet]::Name): the connection broke off)" "a zip that breaks off"
			[Check]::That(($script:got -and (Get-Content -LiteralPath $script:got -Raw) -ceq "another build of the release"), "the zip and its checksums both come from the fallback")

			$net.Reset()
			$net.Respond("gh", [ReleaseNet]::CheckerName, "404 Not Found", $body)
			& $fetch
			& $fallsBack "$firstName ($([ReleaseNet]::CheckerName): HTTP 404)" "a missing checker"
			$minisign = Join-Path $work "minisign.cmd"
			Set-Content -LiteralPath $minisign -Value @("@echo off", "if `"%1`"==`"-v`" echo minisign 2.0.1", "exit /b 0")
			& $fetch $first $second $trusting $minisign
			[Check]::That((& $fromFirst), "with minisign a missing checker does not switch hosts ($($script:failure))")

			$net.Reset()
			$net.Respond("gh", "SHA256SUMS", "404 Not Found", $body)
			& $fetch $first "https://localhost:1/gl"
			$want = "cannot download the release from $firstName (SHA256SUMS: HTTP 404) or from localhost:1 (SHA256SUMS: cannot connect); nothing was installed"
			[Check]::That(($script:failure.Contains($want) -and $script:failure -match "install with -ZipPath"), "both hosts failing names both and -ZipPath ($($script:failure))")
			& $fetch $first ""
			[Check]::That(($script:failure.Contains("cannot download the release from $firstName (SHA256SUMS: HTTP 404); nothing") -and -not $script:switched), "without a fallback the one host is named ($($script:failure))")

			# Server mode takes only the checker from a release host, with the same rules.
			$dir = Join-Path $work "server-mode"
			New-Item -ItemType Directory -Path $dir | Out-Null
			[Stamp]::Registry = "https://localhost:1/releases/download"
			[Stamp]::Fallback = $second
			[Check]::Throws({ [CheckerResolver]::new($dir, $dir, "", "").Resolve($true) }, "from ${secondName}: the certificate of the host is not trusted", "server mode asks the fallback for the checker")
			[Stamp]::Registry = $first
			[Stamp]::Fallback = "https://localhost:1/gl"
			[Check]::Throws({ [CheckerResolver]::new($dir, $dir, "", "").Resolve($true) }, "from ${firstName}: the certificate of the host is not trusted", "server mode does not fall back after a refusal")
		} finally {
			[GwHttp]::IdleTimeout = $defaultTimeout
			$silent.Stop()
			foreach ($listening in $servers) {
				if (-not $listening.HasExited) { $listening.Kill() }
				$listening.Dispose()
			}
		}
	} else {
		Write-Host "SKIP openssl is not available; the pinned client was not exercised"
	}
} catch {
	Write-Host "FAIL $($_.Exception.Message)" -ForegroundColor Red
	[Check]::Failures++
} finally {
	if ($work -and (Test-Path -LiteralPath $work)) {
		Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
	}
}
if ([Check]::Failures -gt 0) {
	exit 1
}
exit 0

#endregion Script Execution
