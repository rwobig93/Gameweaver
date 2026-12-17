<#
.SYNOPSIS
Shared helpers for repository PowerShell scripts. Dot-source this file.

.DESCRIPTION
Enables strict error handling, exports the build environment and provides the Logger, Repo and Shell helpers.

.NOTES
Author: Gameweaver contributors
Source: scripts/lib/common.ps1
#>

#region Environment
$ErrorActionPreference = "Stop"
$env:CARGO_INCREMENTAL = "0"
$env:CARGO_TERM_COLOR = "always"
#endregion

#region Classes
class Logger {
	static [void] Info([string]$message) {
		Write-Host "[info] $message" -ForegroundColor Cyan
	}

	static [void] Ok([string]$message) {
		Write-Host "[ ok ] $message" -ForegroundColor Green
	}

	static [void] Skip([string]$message) {
		Write-Host "[skip] $message" -ForegroundColor DarkGray
	}

	static [void] Warn([string]$message) {
		Write-Host "[warn] $message" -ForegroundColor Yellow
	}

	static [void] Fail([string]$message) {
		Write-Host "[fail] $message" -ForegroundColor Red
	}
}

class Repo {
	# Absolute path of the repository root, resolved from this file's location.
	static [string] Root() {
		return (Resolve-Path (Join-Path $PSScriptRoot "../..")).Path
	}
}

class Shell {
	static [bool] Has([string]$command) {
		return $null -ne (Get-Command $command -ErrorAction SilentlyContinue)
	}

	static [void] Require([string]$command) {
		if (-not [Shell]::Has($command)) {
			throw "missing required command: $command"
		}
	}

	# Runs a native command and throws when it exits non-zero.
	static [void] Run([string]$command, [string[]]$arguments) {
		& $command @arguments
		if ($LASTEXITCODE -ne 0) {
			throw "$command exited with code $LASTEXITCODE"
		}
	}

	# Runs a native command and returns its trimmed output, or an empty string on failure.
	static [string] Capture([string]$command, [string[]]$arguments) {
		try {
			$output = & $command @arguments 2>$null
			if ($LASTEXITCODE -ne 0) {
				return ""
			}
			return (($output | Out-String).Trim())
		} catch {
			return ""
		}
	}
}
#endregion
