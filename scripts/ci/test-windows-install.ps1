<#
.SYNOPSIS
Installs, breaks, upgrades and removes Gameweaver on a throwaway Windows machine.

.DESCRIPTION
For a fresh virtual machine that is discarded or set back afterward: it registers services,
creates accounts and deletes Gameweaver data. Never run it on a machine you keep and never in a
pipeline. It refuses to run without -ThrowawayMachine, without elevation, in CI and where it finds
anything of Gameweaver.

For the zip install script and for the NSIS setup it goes through these steps with the server and
Woven on the same machine:

  1. Installs that are refused or fail: a key file of another user, for the setup a folder with
     other files, and one that stops halfway on a broken configuration file, with what it leaves
     behind
  2. The same install again: service, recovery actions, install kind
  3. Sign-up, enrollment and the host shown as online with its install kind
  4. Both processes killed and restarted by Windows
  5. An upgrade: files and service, the folder for updates that older versions did not make, and
     the host is online again
  6. Uninstall with its data and accounts. For the setup a file of somebody else in the install
     folder stays

With -Method Both it then removes a setup install of Woven with uninstall.ps1 and installs the zip.

It does not start a game server and does not update from the web app: both need the internet or a
signed release, so check them by hand.

Exit: 0 all checks passed; 1 a check or step failed; 2 refused, nothing was changed.

.PARAMETER PackageDir
Folder with the server and Woven zips and setups of one version for this architecture.

.PARAMETER UpgradeDir
The same of a later version. Without it the upgrade step installs PackageDir again.

.PARAMETER Method
Script, Setup or Both.

.PARAMETER Shell
The PowerShell that runs install.ps1: powershell.exe or pwsh.exe.

.PARAMETER ThrowawayMachine
Confirms that this machine may be changed and its Gameweaver data deleted.

.EXAMPLE
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\ci\test-windows-install.ps1 -PackageDir C:\packages -ThrowawayMachine

.NOTES
Author: Gameweaver contributors
Source: scripts/ci/test-windows-install.ps1
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$PackageDir,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$UpgradeDir,

	[Parameter(Mandatory = $false)]
	[ValidateSet("Script", "Setup", "Both")]
	[string]$Method = "Both",

	[Parameter(Mandatory = $false)]
	[ValidateSet("powershell.exe", "pwsh.exe")]
	[string]$Shell = "powershell.exe",

	[Parameter(Mandatory = $false)]
	[switch]$ThrowawayMachine
)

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

	# For a step the following ones depend on.
	static [void] Must([bool]$condition, [string]$name) {
		[Check]::That($condition, $name)
		if (-not $condition) {
			throw "cannot go on after: $name"
		}
	}
}

class Machine {
	static [string[]] $Accounts = @("gameweaver-game", "gameweaver-steam")

	static [string] ProgramFiles() {
		return Join-Path $env:ProgramW6432 "Gameweaver"
	}

	static [string] DataRoot() {
		return Join-Path $env:ProgramData "Gameweaver"
	}

	static [bool] IsElevated() {
		$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
		return ([Security.Principal.WindowsPrincipal]$identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
	}

	static [bool] HasAccount([string]$name) {
		return @(Get-CimInstance Win32_UserAccount -Filter "LocalAccount=True AND Name='$name'").Count -gt 0
	}

	# Everything of Gameweaver on this machine.
	static [string[]] Traces() {
		$found = @(Get-Service -Name "Gameweaver*" -ErrorAction SilentlyContinue | ForEach-Object { "service $($_.Name)" })
		foreach ($path in @([Machine]::ProgramFiles(), [Machine]::DataRoot(), "HKLM:\Software\Gameweaver")) {
			if (Test-Path -LiteralPath $path) {
				$found += $path
			}
		}
		foreach ($account in [Machine]::Accounts) {
			if ([Machine]::HasAccount($account)) {
				$found += "account $account"
			}
		}
		return $found
	}

	# Why this machine must not be touched; empty when it may.
	static [string[]] Refusals([bool]$confirmed, [bool]$elevated, [bool]$pipeline, [string[]]$traces) {
		$reasons = @()
		if (-not $confirmed) {
			$reasons += "-ThrowawayMachine is missing: this test changes the machine and deletes Gameweaver data"
		}
		if ($pipeline) {
			$reasons += "it runs in a pipeline, and runners are kept"
		}
		if (-not $elevated) {
			$reasons += "it needs an elevated PowerShell (Run as administrator)"
		}
		foreach ($trace in $traces) {
			$reasons += "Gameweaver is already here: $trace"
		}
		return $reasons
	}

	static [int] ServicePid([string]$name) {
		$service = Get-CimInstance Win32_Service -Filter "Name='$name'"
		if ($null -eq $service -or $service.State -ne "Running") {
			return 0
		}
		return [int]$service.ProcessId
	}

	# Waits until the block returns true; false when the time is over.
	static [bool] WaitFor([scriptblock]$ready, [int]$seconds) {
		$watch = [Diagnostics.Stopwatch]::StartNew()
		while ($watch.Elapsed.TotalSeconds -lt $seconds) {
			if (& $ready) {
				return $true
			}
			Start-Sleep -Milliseconds 500
		}
		return $false
	}
}

# The files of one version for this architecture.
class Packages {
	[string] $Dir

	Packages([string]$dir) {
		$this.Dir = (Resolve-Path -LiteralPath $dir).Path
	}

	[string] File([string]$component, [string]$method) {
		$arch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "aarch64" } else { "x86_64" }
		$pattern = if ($method -eq "Setup") { "gameweaver-$component-*-$arch-setup.exe" } else { "gameweaver-$component-*-$arch-pc-windows-msvc.zip" }
		$files = @(Get-ChildItem -LiteralPath $this.Dir -File | Where-Object { $_.Name -like $pattern })
		if ($files.Count -ne 1) {
			throw "$($this.Dir) must hold exactly one $pattern, not $($files.Count)"
		}
		return $files[0].FullName
	}
}

# The server's API on this machine, signed in as the first admin.
class Api {
	[string] $Base = "http://127.0.0.1:7080/api/v1"
	[string] $Cookie = ""
	[object] $Client

	Api() {
		$handler = New-Object Net.Http.HttpClientHandler
		# The session cookie can be marked Secure, which a cookie container keeps back on http.
		$handler.UseCookies = $false
		$this.Client = New-Object Net.Http.HttpClient($handler)
	}

	[object] Send([string]$verb, [string]$path, [object]$body) {
		$request = New-Object Net.Http.HttpRequestMessage((New-Object Net.Http.HttpMethod($verb)), "$($this.Base)$path")
		$request.Headers.Add("X-GW-CSRF", "1")
		if ($this.Cookie) {
			$request.Headers.Add("Cookie", $this.Cookie)
		}
		if ($null -ne $body) {
			$request.Content = New-Object Net.Http.StringContent((ConvertTo-Json -InputObject $body -Compress), [Text.Encoding]::UTF8, "application/json")
		}
		$response = $this.Client.SendAsync($request).GetAwaiter().GetResult()
		$text = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
		if (-not $response.IsSuccessStatusCode) {
			throw "$verb $path answered $([int]$response.StatusCode): $text"
		}
		if ($response.Headers.Contains("Set-Cookie")) {
			$this.Cookie = (@($response.Headers.GetValues("Set-Cookie"))[0] -split ";")[0]
		}
		return ConvertFrom-Json $text
	}

	[bool] IsUp() {
		try {
			[void]$this.Send("GET", "/setup", $null)
			return $true
		} catch {
			return $false
		}
	}

	# The first-run setup, with a password nobody needs again.
	[void] SignUp() {
		$token = ([IO.File]::ReadAllText((Join-Path ([Machine]::DataRoot()) "data\setup-token"))).Trim()
		$password = [Guid]::NewGuid().ToString("N") + [Guid]::NewGuid().ToString("N")
		[void]$this.Send("POST", "/setup", @{ token = $token; username = "installtest"; email = "installtest@example.test"; password = $password })
	}

	# The only host, or $null.
	[object] Host() {
		$hosts = @($this.Send("GET", "/hosts", $null).items)
		if ($hosts.Count -eq 0) {
			return $null
		}
		return $hosts[0]
	}

	[bool] HostIsOnline([string]$kind) {
		try {
			$found = $this.Host()
			return $null -ne $found -and $found.status -eq "online" -and $found.install_kind -eq $kind
		} catch {
			return $false
		}
	}
}

# One pass through the life of the server and Woven with one way to install them.
class Lifecycle {
	[string] $Method
	[string] $Kind
	[string] $Scripts
	[string] $Shell
	[string] $Output = ""

	Lifecycle([string]$method, [string]$scripts, [string]$shell) {
		$this.Method = $method
		$this.Kind = if ($method -eq "Setup") { "nsis" } else { "zip" }
		$this.Scripts = $scripts
		$this.Shell = $shell
	}

	[string] Title([string]$component) {
		return $component.Substring(0, 1).ToUpperInvariant() + $component.Substring(1)
	}

	[string] Service([string]$component) {
		return "Gameweaver$($this.Title($component))"
	}

	[string] InstallDir([string]$component) {
		return Join-Path ([Machine]::ProgramFiles()) $this.Title($component)
	}

	[string] ConfigFile([string]$component) {
		$name = if ($component -eq "woven") { "Woven\woven.toml" } else { "server.toml" }
		return Join-Path ([Machine]::DataRoot()) $name
	}

	# Runs a script of packaging\windows; its output is shown and kept in Output.
	[int] RunScript([string]$name, [string[]]$arguments) {
		$script = Join-Path $this.Scripts $name
		# Windows PowerShell turns every error line of the child into a terminating error otherwise.
		$ErrorActionPreference = "Continue"
		$lines = & $this.Shell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $script @arguments 2>&1 | ForEach-Object { "$_" }
		$code = $LASTEXITCODE
		$this.Output = @($lines) -join "`n"
		Write-Host $this.Output -ForegroundColor DarkGray
		return $code
	}

	[int] Install([string]$component, [object]$packages) {
		$file = $packages.File($component, $this.Method)
		if ($this.Method -eq "Setup") {
			$this.Output = ""
			return (Start-Process -FilePath $file -ArgumentList "/S" -Wait -PassThru).ExitCode
		}
		return $this.RunScript("install.ps1", @("-Component", $component, "-ZipPath", $file, "-Yes"))
	}

	# The configuration file cannot be read, so the step that registers the service, or for Woven
	# the one before it, fails after files and accounts were created.
	[void] FailHalfway([string]$component, [object]$packages) {
		$config = $this.ConfigFile($component)
		[void][IO.Directory]::CreateDirectory((Split-Path -Parent $config))
		[IO.File]::WriteAllText($config, "this is not toml")
		$code = $this.Install($component, $packages)
		[Check]::Must(($code -ne 0), "$component $($this.Kind): an install with a broken configuration fails (exit $code)")
		if ($this.Method -eq "Script") {
			[Check]::That(($this.Output -match "run the same command again"), "$component $($this.Kind): the failure says that it can be run again")
		} else {
			[Check]::That(($code -eq 5), "$component $($this.Kind): the setup reports a failed step")
		}
		[Check]::That(($null -eq (Get-Service -Name $this.Service($component) -ErrorAction SilentlyContinue)), "$component $($this.Kind): no service is left behind")
		[Check]::That((Test-Path -LiteralPath (Join-Path $this.InstallDir($component) "gw-$component.exe")), "$component $($this.Kind): the program files are left behind")
		Remove-Item -LiteralPath $config
	}

	# A key that another account owns must stop the server install and stay as it is.
	[void] RefusePlantedKey([object]$packages) {
		$root = [Machine]::DataRoot()
		$key = Join-Path $root "kek"
		$planted = "0" * 64
		[void][IO.Directory]::CreateDirectory($root)
		[IO.File]::WriteAllText($key, $planted)
		# The local group Guests stands in for another user.
		$null = & "$env:SystemRoot\System32\icacls.exe" $key /setowner "*S-1-5-32-546"
		$code = $this.Install("server", $packages)
		[Check]::Must(($code -ne 0), "server $($this.Kind): a key file of another user stops the install (exit $code)")
		if ($this.Method -eq "Script") {
			[Check]::That(($this.Output -match "kek already exists and is owned by" -and $this.Output -match "setowner"), "server $($this.Kind): the message names the key file and how to go on")
		}
		[Check]::That(($null -eq (Get-Service -Name $this.Service("server") -ErrorAction SilentlyContinue)), "server $($this.Kind): no service runs with the key of another user")
		[Check]::That(([IO.File]::ReadAllText($key) -ceq $planted), "server $($this.Kind): the refused key file is kept")
		Remove-Item -LiteralPath $key -Force
	}

	# The setup must not take over a folder that holds other files.
	[void] RefuseUsedFolder([string]$component, [object]$packages) {
		$dir = Join-Path $env:SystemDrive "gw-install-test-$([Guid]::NewGuid().ToString("N"))"
		$note = Join-Path $dir "note.txt"
		[void][IO.Directory]::CreateDirectory($dir)
		[IO.File]::WriteAllText($note, "mine")
		$code = (Start-Process -FilePath $packages.File($component, "Setup") -ArgumentList "/S /D=$dir" -Wait -PassThru).ExitCode
		[Check]::That(($code -eq 6), "$component $($this.Kind): the setup refuses a folder with other files (exit $code)")
		[Check]::That((@(Get-ChildItem -LiteralPath $dir -Force).Count -eq 1 -and (Test-Path -LiteralPath $note)), "$component $($this.Kind): the refused folder is unchanged")
		Remove-Item -LiteralPath $note, $dir -Force
	}

	[void] FirstInstall([string]$component, [object]$packages) {
		if ($this.Method -eq "Setup") {
			$this.RefuseUsedFolder($component, $packages)
		}
		if ($component -eq "server") {
			$this.RefusePlantedKey($packages)
		}
		$this.FailHalfway($component, $packages)
		$code = $this.Install($component, $packages)
		[Check]::Must(($code -eq 0), "$component $($this.Kind): the install works when it is run again (exit $code)")
		$this.CheckInstalled($component)
		# The numbers only: the words around them are in the language of Windows.
		$recovery = & "$env:SystemRoot\System32\sc.exe" qfailure $this.Service($component) | Out-String
		[Check]::That(($recovery -match "86400" -and $recovery -match "10000" -and $recovery -match "30000" -and $recovery -match "60000"), "$component $($this.Kind): Windows restarts the service after 10, 30 and 60 s")
		if ($component -eq "woven") {
			foreach ($account in [Machine]::Accounts) {
				[Check]::That([Machine]::HasAccount($account), "$component $($this.Kind): the account $account exists")
			}
			$stored = @(Get-ChildItem -LiteralPath (Join-Path ([Machine]::DataRoot()) "Woven\state\accounts") -File -ErrorAction SilentlyContinue)
			[Check]::That(($stored.Count -ge 2), "$component $($this.Kind): the passwords of both accounts are stored")
			[Check]::That((Test-Path -LiteralPath (Join-Path ([Machine]::DataRoot()) "Woven\updates") -PathType Container), "$component $($this.Kind): the update spool exists")
		}
	}

	[void] CheckInstalled([string]$component) {
		$name = $this.Service($component)
		[Check]::Must([Machine]::WaitFor({ [Machine]::ServicePid($name) -ne 0 }.GetNewClosure(), 60), "$component $($this.Kind): the service runs")
		$text = [IO.File]::ReadAllText((Join-Path $this.InstallDir($component) "install-kind")).Trim()
		[Check]::That(($text -ceq $this.Kind), "$component $($this.Kind): the install kind is $($this.Kind)")
		[Check]::That(($null -ne (Get-Service -Name "GameweaverUpdate$($this.Title($component))" -ErrorAction SilentlyContinue)), "$component $($this.Kind): the update helper is registered")
	}

	# Hosts need a name for the server; the setting is read at the start.
	[void] PublishServer() {
		Add-Content -LiteralPath $this.ConfigFile("server") -Value @("", "[woven]", "public_host = '$($env:COMPUTERNAME.ToLowerInvariant())'")
		Restart-Service -Name $this.Service("server")
	}

	[void] Enroll([object]$api) {
		$created = $api.Send("POST", "/hosts/enrollments", @{ label = "installtest" })
		$exe = Join-Path $this.InstallDir("woven") "gw-woven.exe"
		$created.token | & $exe enroll --server $created.server_url --ca-sha256 $created.ca_sha256 --token-file - | Out-Host
		[Check]::Must(($LASTEXITCODE -eq 0), "woven $($this.Kind): the host enrolls")
	}

	[void] CheckOnline([object]$api, [string]$when) {
		$expected = $this.Kind
		[Check]::That([Machine]::WaitFor({ $api.HostIsOnline($expected) }.GetNewClosure(), 120), "woven $($this.Kind): the host is online as a $expected install $when")
	}

	[void] Kill([string]$component) {
		$name = $this.Service($component)
		$old = [Machine]::ServicePid($name)
		Stop-Process -Id $old -Force
		$watch = [Diagnostics.Stopwatch]::StartNew()
		$restarted = [Machine]::WaitFor({ [Machine]::ServicePid($name) -notin @(0, $old) }.GetNewClosure(), 60)
		[Check]::That($restarted, "$component $($this.Kind): Windows restarts the killed process (after $([int]$watch.Elapsed.TotalSeconds) s)")
	}

	[void] Uninstall([string]$component) {
		$dir = $this.InstallDir($component)
		$note = Join-Path $dir "note.txt"
		if ($this.Method -eq "Setup") {
			[IO.File]::WriteAllText($note, "mine")
			# It goes on as a copy below %TEMP%, so its end is seen by what it removes last.
			Start-Process -FilePath (Join-Path $dir "uninstall.exe") -ArgumentList "/S /PURGE=1 /STOPSERVERS=1" -Wait
		} else {
			$code = $this.RunScript("uninstall.ps1", @("-Component", $component, "-Purge", "-Force"))
			[Check]::That(($code -eq 0), "$component $($this.Kind): the uninstall reports success")
		}
		$config = $this.ConfigFile($component)
		if ($this.Method -eq "Setup") {
			$alone = [Machine]::WaitFor({ (@(Get-ChildItem -LiteralPath $dir -Force -ErrorAction SilentlyContinue).Name -join " ") -ceq "note.txt" }.GetNewClosure(), 120)
			[Check]::That($alone, "$component $($this.Kind): the uninstaller leaves only the file of somebody else")
			# The uninstaller may still be busy below %ProgramData%, never in this folder.
			Remove-Item -LiteralPath $dir -Recurse -Force
		}
		$gone = [Machine]::WaitFor({ -not (Test-Path -LiteralPath $dir) -and -not (Test-Path -LiteralPath $config) }.GetNewClosure(), 120)
		[Check]::That($gone, "$component $($this.Kind): program files and configuration are removed")
		$services = @(Get-Service -Name $this.Service($component), "GameweaverUpdate$($this.Title($component))" -ErrorAction SilentlyContinue)
		[Check]::That(($services.Count -eq 0), "$component $($this.Kind): both services are removed")
		if ($component -eq "woven") {
			$left = @([Machine]::Accounts | Where-Object { [Machine]::HasAccount($_) })
			[Check]::That(($left.Count -eq 0), "$component $($this.Kind): the accounts are removed")
		}
	}

	[void] Run([object]$packages, [object]$upgrade) {
		$this.FirstInstall("server", $packages)
		$this.PublishServer()
		$api = [Api]::new()
		[Check]::Must([Machine]::WaitFor({ $api.IsUp() }.GetNewClosure(), 60), "server $($this.Kind): the API answers")
		$api.SignUp()

		$this.FirstInstall("woven", $packages)
		$this.Enroll($api)
		$this.CheckOnline($api, "after enrollment")

		foreach ($component in @("woven", "server")) {
			$this.Kill($component)
		}
		$this.CheckOnline($api, "after both processes were killed")

		# Woven 0.4.0 and older did not make this folder.
		$spool = Join-Path ([Machine]::DataRoot()) "Woven\updates"
		Remove-Item -LiteralPath $spool -Recurse -Force
		foreach ($component in @("server", "woven")) {
			$code = $this.Install($component, $upgrade)
			[Check]::Must(($code -eq 0), "$component $($this.Kind): the upgrade works (exit $code)")
			$this.CheckInstalled($component)
		}
		$rules = if (Test-Path -LiteralPath $spool -PathType Container) { (Get-Acl -LiteralPath $spool).Sddl } else { "" }
		[Check]::That(($rules -match "^O:BA.*D:P" -and $rules -match "0x1301bf;;;S-1-5-80-"), "woven $($this.Kind): the upgrade makes the folder for updates ($rules)")
		$this.CheckOnline($api, "after the upgrade")

		foreach ($component in @("woven", "server")) {
			$this.Uninstall($component)
		}
	}
}

#endregion Classes

#region Script Execution

# Dot-sourcing loads the classes only, for tests.
if ($MyInvocation.InvocationName -ne ".") {
	try {
		$pipeline = [bool]$env:CI -or [bool]$env:GITLAB_CI
		$refusals = @([Machine]::Refusals($ThrowawayMachine.IsPresent, [Machine]::IsElevated(), $pipeline, [Machine]::Traces()))
		if ($refusals.Count -gt 0) {
			Write-Host "REFUSED, nothing was changed:" -ForegroundColor Red
			$refusals | ForEach-Object { Write-Host "  $_" }
			Exit 2
		}
		if (-not $PackageDir) {
			throw "-PackageDir is missing"
		}
		Add-Type -AssemblyName System.Net.Http
		$scripts = Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) "packaging\windows"
		$packages = [Packages]::new($PackageDir)
		$upgrade = if ($UpgradeDir) { [Packages]::new($UpgradeDir) } else { $packages }
		$methods = if ($Method -eq "Both") { @("Script", "Setup") } else { @($Method) }
		# A missing file stops the test before the first change.
		foreach ($name in $methods) {
			foreach ($component in @("server", "woven")) {
				[void]$packages.File($component, $name)
				[void]$upgrade.File($component, $name)
			}
		}
		foreach ($name in $methods) {
			Write-Host "== $name" -ForegroundColor Cyan
			[Lifecycle]::new($name, $scripts, $Shell).Run($packages, $upgrade)
		}
		if ($Method -eq "Both") {
			Write-Host "== Setup, then script" -ForegroundColor Cyan
			$setup = [Lifecycle]::new("Setup", $scripts, $Shell)
			$zip = [Lifecycle]::new("Script", $scripts, $Shell)
			[Check]::Must(($setup.Install("woven", $packages) -eq 0), "woven nsis: installs again")
			$zip.Uninstall("woven")
			$keys = @("HKLM:\Software\Gameweaver\Woven", "HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\GameweaverWoven" | Where-Object { Test-Path -LiteralPath $_ })
			[Check]::That(($keys.Count -eq 0), "woven zip: uninstall.ps1 removes the registry keys of the setup")
			[Check]::Must(($zip.Install("woven", $packages) -eq 0), "woven zip: installs after a removed setup install")
			$zip.CheckInstalled("woven")
			$zip.Uninstall("woven")
		}
		if ([Check]::Failures -gt 0) {
			throw "$([Check]::Failures) checks failed"
		}
		Write-Host "All checks passed" -ForegroundColor Green
		Exit 0
	} catch {
		Write-Host "FAILURE: $($PSItem.Exception.Message)" -ForegroundColor Red
		Exit 1
	}
}

#endregion Script Execution
