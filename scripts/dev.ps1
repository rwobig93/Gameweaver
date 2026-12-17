<#
.SYNOPSIS
Runs gw-server and the web dev server together; Ctrl+C stops both.

.EXAMPLE
./scripts/dev.ps1

.NOTES
Author: Gameweaver contributors
Source: scripts/dev.ps1
#>
[CmdletBinding()]
param()

#region Script Execution
. (Join-Path $PSScriptRoot "lib/common.ps1")

$procs = @()
try {
	$root = [Repo]::Root()
	Set-Location $root
	[Shell]::Require("cargo")
	[Shell]::Require("pnpm")

	[Logger]::Info("starting gw-server")
	$procs += Start-Process -FilePath "cargo" -ArgumentList @("run", "-p", "gw-server", "--", "run", "--config", "dev/server.dev.toml") -WorkingDirectory $root -NoNewWindow -PassThru

	[Logger]::Info("starting web dev server")
	$procs += Start-Process -FilePath "pnpm" -ArgumentList @("dev") -WorkingDirectory (Join-Path $root "web") -NoNewWindow -PassThru

	# Return as soon as either process exits; the finally block stops the other.
	Wait-Process -InputObject $procs -Any
} catch {
	[Logger]::Fail($PSItem.ToString())
	Exit 1
} finally {
	foreach ($proc in $procs) {
		if (-not $proc.HasExited) {
			# Kill the whole tree so cargo/pnpm children do not outlive the script.
			& taskkill.exe /PID $proc.Id /T /F 2>&1 | Out-Null
		}
	}
}
#endregion
