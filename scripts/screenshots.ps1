<#
.SYNOPSIS
Regenerates the documentation screenshots by running scripts/screenshots.sh --docker in Git Bash.

.DESCRIPTION
The screenshot script is written for Bash, so this wrapper locates Git Bash and hands over. The build and the capture run in the pinned Linux containers, so the images match on every platform; Docker must be running.

.PARAMETER Arguments
Extra arguments passed on to `playwright test`, for example a test title filter.

.EXAMPLE
./scripts/screenshots.ps1

.EXAMPLE
./scripts/screenshots.ps1 -g admin-hosts

.NOTES
Author: Gameweaver contributors
Source: scripts/screenshots.ps1
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false, ValueFromRemainingArguments = $true)]
	[ValidateNotNull()]
	[string[]]$Arguments = @()
)

#region Script Execution
. (Join-Path $PSScriptRoot "lib/common.ps1")

try {
	$root = [Repo]::Root()
	Set-Location $root
	$bash = [GitBash]::Find()
	[Logger]::Info("running scripts/screenshots.sh --docker")
	[Shell]::Run($bash, @("scripts/screenshots.sh", "--docker") + $Arguments)
} catch {
	[Logger]::Fail($PSItem.ToString())
	Exit 1
}
#endregion

#region Classes
class GitBash {
	# Prefers a bash on PATH that is not the WSL launcher, then the Git for Windows install.
	static [string] Find() {
		$candidates = @(
			(Join-Path $env:ProgramFiles "Git/bin/bash.exe"),
			(Join-Path ${env:ProgramFiles(x86)} "Git/bin/bash.exe")
		)
		foreach ($candidate in $candidates) {
			if ($candidate -and (Test-Path $candidate)) {
				return $candidate
			}
		}
		$found = Get-Command "bash" -ErrorAction SilentlyContinue
		if ($found -and $found.Source -notmatch "System32") {
			return $found.Source
		}
		throw "Git Bash was not found; install Git for Windows or run scripts/screenshots.sh from a Bash shell"
	}
}
#endregion
