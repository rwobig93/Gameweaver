<#
.SYNOPSIS
Removes the Gameweaver server or Woven service and its program files.

.DESCRIPTION
Run from an elevated Windows PowerShell 5.1 or PowerShell 7 prompt. Stops and deletes the
Windows service and the update helper service of the component, removes
%ProgramFiles%\Gameweaver\<Component>, the registry keys the setup program made for that folder
and, for the server, the firewall rule the installer added. Configuration, data, the key file and
(for Woven) the host identity, the game servers' files and the accounts are kept unless -Purge is
given.

Woven keeps game servers running when its service stops. Before it removes anything, this
script lists the game server processes it finds and stops them, after asking (or with -Force).

.PARAMETER Component
server or woven.

.PARAMETER Purge
Also delete the component's data below %ProgramData%\Gameweaver, including the server's key file
and the Woven host identity and game server files, and remove the gameweaver-game and
gameweaver-steam accounts the installer created. The key file cannot be recreated: encrypted
secrets in a database backup are lost without it.

.PARAMETER Force
Do not ask before stopping game servers or deleting data.

.EXAMPLE
.\uninstall.ps1 -Component server

.EXAMPLE
.\uninstall.ps1 -Component woven -Purge

.NOTES
Author: Gameweaver contributors
Source: packaging/windows/uninstall.ps1
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $true)]
	[ValidateSet("server", "woven")]
	[string]$Component,

	[Parameter(Mandatory = $false)]
	[switch]$Purge,

	[Parameter(Mandatory = $false)]
	[switch]$Force
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = "Stop"

#region Classes

class Logger {
	static [void] Info([string]$message) {
		Write-Host $message -ForegroundColor Cyan
	}

	static [void] Success([string]$message) {
		Write-Host $message -ForegroundColor Green
	}

	static [void] Warn([string]$message) {
		Write-Host "WARNING: $message" -ForegroundColor Yellow
	}
}

class Layout {
	[string] $Component
	[string] $Title
	[string] $InstallDir
	[string] $ProgramFilesRoot
	[string] $DataRoot
	[string] $ServiceName

	Layout([string]$component) {
		$this.Component = $component
		$this.Title = $component.Substring(0, 1).ToUpperInvariant() + $component.Substring(1)
		$programFiles = if ($env:ProgramW6432) { $env:ProgramW6432 } else { $env:ProgramFiles }
		$this.ProgramFilesRoot = Join-Path $programFiles "Gameweaver"
		$this.InstallDir = Join-Path $this.ProgramFilesRoot $this.Title
		$this.DataRoot = Join-Path $env:ProgramData "Gameweaver"
		$this.ServiceName = "Gameweaver" + $this.Title
	}

	[string] Exe() {
		return Join-Path $this.InstallDir "gw-$($this.Component).exe"
	}

	# The helper in the newest version directory, or $null.
	[string] Helper() {
		$bin = Join-Path $this.InstallDir "UpdateHelper\bin"
		if (-not (Test-Path -LiteralPath $bin)) {
			return $null
		}
		$newest = Get-ChildItem -LiteralPath $bin -Directory |
			Where-Object { $_.Name -match "^[0-9]+\.[0-9]+\.[0-9]+" -and (Test-Path -LiteralPath (Join-Path $_.FullName "gw-update-helper.exe")) } |
			Sort-Object { [version]($_.Name -replace "[-+].*$", "") } |
			Select-Object -Last 1
		if ($null -eq $newest) {
			return $null
		}
		return Join-Path $newest.FullName "gw-update-helper.exe"
	}

	# Everything -Purge deletes below %ProgramData%\Gameweaver.
	[string[]] PurgePaths() {
		$paths = @(Join-Path $this.DataRoot "UpdateHelper\$($this.Component)")
		if ($this.Component -eq "server") {
			$paths += @("server.toml", "kek", "data", "logs", "Server") | ForEach-Object { Join-Path $this.DataRoot $_ }
		} else {
			$paths += Join-Path $this.DataRoot "Woven"
		}
		return $paths
	}
}

class Cleaner {
	[object] $Layout

	Cleaner([object]$layout) {
		$this.Layout = $layout
	}

	static [bool] IsElevated() {
		$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
		return ([Security.Principal.WindowsPrincipal]$identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
	}

	# Game server supervisors (gw-shim.exe copies below the Woven state) and their descendants.
	[object[]] GameProcesses() {
		$root = (Join-Path $this.Layout.DataRoot "Woven\").ToLowerInvariant()
		$all = @(Get-CimInstance Win32_Process)
		$shims = @($all | Where-Object { $_.ExecutablePath -and $_.ExecutablePath.ToLowerInvariant().StartsWith($root) })
		return $shims
	}

	[void] StopGameProcesses() {
		foreach ($process in $this.GameProcesses()) {
			& "$env:SystemRoot\System32\taskkill.exe" /PID $process.ProcessId /T /F | Out-Null
		}
	}

	[void] StopService([string]$name) {
		$service = Get-Service -Name $name -ErrorAction SilentlyContinue
		if ($service -and $service.Status -ne "Stopped") {
			$service.Stop()
			$service.WaitForStatus("Stopped", [TimeSpan]::FromSeconds(190))
		}
	}

	[void] RemoveService([string]$name) {
		if (Get-Service -Name $name -ErrorAction SilentlyContinue) {
			& "$env:SystemRoot\System32\sc.exe" delete $name | Out-Null
		}
	}

	[void] RemoveTree([string]$path) {
		if (Test-Path -LiteralPath $path) {
			Remove-Item -LiteralPath $path -Recurse -Force
		}
	}

	# Removes what the setup program wrote below the Software key: its own key and the entry in
	# Apps and features. Returns "", or the folder the keys describe when that is another one; its
	# uninstaller needs them.
	[string] RemoveSetupKeys([Microsoft.Win32.RegistryKey]$software) {
		$key = $software.OpenSubKey("Gameweaver\$($this.Layout.Title)")
		if ($null -ne $key) {
			$folder = ""
			try {
				$folder = [string]$key.GetValue("InstallDir")
				if (-not $folder) {
					$folder = [string]$key.GetValue("Unfinished")
				}
			} finally {
				$key.Dispose()
			}
			if ($folder -and $folder.TrimEnd("\") -ne $this.Layout.InstallDir) {
				return $folder
			}
			$software.DeleteSubKeyTree("Gameweaver\$($this.Layout.Title)", $false)
		}
		$software.DeleteSubKeyTree("Microsoft\Windows\CurrentVersion\Uninstall\$($this.Layout.ServiceName)", $false)
		$parent = $software.OpenSubKey("Gameweaver")
		if ($null -ne $parent) {
			$empty = $parent.SubKeyCount -eq 0 -and $parent.ValueCount -eq 0
			$parent.Dispose()
			if ($empty) {
				$software.DeleteSubKey("Gameweaver", $false)
			}
		}
		return ""
	}
}

#endregion Classes

#region Script Execution

function Confirm-Action {
	param([string]$Question)
	if ($Force) {
		return $true
	}
	return (Read-Host "$Question [y/N]") -match "^(y|yes)$"
}

try {
	if (-not [Cleaner]::IsElevated()) {
		throw "run this script from an elevated PowerShell (Run as administrator)"
	}
	$layout = [Layout]::new($Component)
	$cleaner = [Cleaner]::new($layout)

	if ($Component -eq "woven") {
		$games = @($cleaner.GameProcesses())
		if ($games.Count -gt 0) {
			[Logger]::Warn("$($games.Count) game server process(es) are running:")
			foreach ($game in $games) {
				Write-Host "  PID $($game.ProcessId)  $($game.ExecutablePath)"
			}
			if (-not (Confirm-Action "Stop them?")) {
				throw "canceled; the game servers keep running and nothing was removed"
			}
		}
	}
	if ($Purge) {
		[Logger]::Warn("-Purge deletes:")
		$layout.PurgePaths() | ForEach-Object { Write-Host "  $_" }
		if (-not (Confirm-Action "Delete this data permanently?")) {
			throw "canceled; nothing was removed"
		}
	}

	[Logger]::Info("Stopping the services")
	$cleaner.StopService($layout.ServiceName)
	if ($Component -eq "woven") {
		$cleaner.StopGameProcesses()
	}
	$helper = $layout.Helper()
	$helperService = "GameweaverUpdate" + $layout.Title
	$cleaner.StopService($helperService)
	if ($helper -and (Get-Service -Name $helperService -ErrorAction SilentlyContinue)) {
		& $helper service uninstall --component $Component
	}
	$cleaner.RemoveService($helperService)
	$cleaner.RemoveService($layout.ServiceName)

	if ($Component -eq "server") {
		& "$env:SystemRoot\System32\netsh.exe" advfirewall firewall delete rule name="Gameweaver Woven listener" 2>&1 | Out-Null
	}
	[Logger]::Info("Removing $($layout.InstallDir)")
	$cleaner.RemoveTree($layout.InstallDir)
	if ((Test-Path -LiteralPath $layout.ProgramFilesRoot) -and -not (Get-ChildItem -LiteralPath $layout.ProgramFilesRoot -Force)) {
		Remove-Item -LiteralPath $layout.ProgramFilesRoot
	}
	$machine = [Microsoft.Win32.RegistryKey]::OpenBaseKey([Microsoft.Win32.RegistryHive]::LocalMachine, [Microsoft.Win32.RegistryView]::Registry64)
	$software = $machine.OpenSubKey("Software", $true)
	try {
		$other = $cleaner.RemoveSetupKeys($software)
	} finally {
		$software.Dispose()
		$machine.Dispose()
	}
	if ($other) {
		[Logger]::Warn("the setup program installed this component in $other; that folder was kept. Remove it with its uninstall.exe, or run the setup again if it did not finish")
	}

	if ($Purge) {
		foreach ($path in $layout.PurgePaths()) {
			$cleaner.RemoveTree($path)
		}
		if ($Component -eq "woven") {
			foreach ($account in @("gameweaver-game", "gameweaver-steam")) {
				if (Get-LocalUser -Name $account -ErrorAction SilentlyContinue) {
					Remove-LocalUser -Name $account
				}
			}
		}
		[Logger]::Success("Removed the $Component service, its files and its data")
	} else {
		[Logger]::Success("Removed the $Component service and its program files; data and configuration were kept")
	}
} catch {
	Write-Host "FAILURE: $($_.Exception.Message)" -ForegroundColor Red
	exit 1
}

#endregion Script Execution
