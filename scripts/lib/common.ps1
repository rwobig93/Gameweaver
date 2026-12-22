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

# Stamps the release version into Cargo.toml and Cargo.lock in the working tree only, like
# scripts/ci/set-version.sh (which also rewrites web/package.json; the web bundle is built elsewhere).
class GwVersion {
	static [string] $SemverPattern = "^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$"

	# The argument, $env:GW_VERSION, the first line of the VERSION file, or 0.0.0-dev+<short commit>.
	static [string] Resolve([string]$root, [string]$requested) {
		$version = $requested
		if (-not $version) {
			$version = $env:GW_VERSION
		}
		if (-not $version -and (Test-Path -LiteralPath (Join-Path $root "VERSION"))) {
			$version = (Get-Content -LiteralPath (Join-Path $root "VERSION") -TotalCount 1).Trim()
		}
		if (-not $version) {
			$version = "0.0.0-dev+" + [Shell]::Capture("git", @("-C", $root, "rev-parse", "--short=12", "HEAD"))
		}
		if ($version -notmatch [GwVersion]::SemverPattern) {
			throw "not a semantic version: '$version'"
		}
		return $version
	}

	# Replaces the workspace version and returns the version it replaced.
	static [string] RewriteManifest([string]$root, [string]$version) {
		$file = Join-Path $root "Cargo.toml"
		$text = [IO.File]::ReadAllText($file)
		$pattern = '(?ms)(^\[workspace\.package\][^\[]*?^version\s*=\s*")([^"]*)(")'
		$match = [regex]::Match($text, $pattern)
		if (-not $match.Success) {
			throw "no [workspace.package] version in Cargo.toml"
		}
		$new = $text.Substring(0, $match.Groups[2].Index) + $version + $text.Substring($match.Groups[2].Index + $match.Groups[2].Length)
		[IO.File]::WriteAllText($file, $new, (New-Object Text.UTF8Encoding($false)))
		return $match.Groups[2].Value
	}

	# Workspace crates are the Cargo.lock packages named gw-* without a source line.
	static [void] RewriteLock([string]$root, [string]$old, [string]$version) {
		$file = Join-Path $root "Cargo.lock"
		$text = [IO.File]::ReadAllText($file)
		$pattern = '(name = "gw-[^"]+"\r?\nversion = ")' + [regex]::Escape($old) + '("\r?\n(?!source|checksum))'
		$count = [regex]::Matches($text, $pattern).Count
		if ($count -eq 0) {
			throw "no workspace crate with version $old in Cargo.lock"
		}
		$new = [regex]::Replace($text, $pattern, ('${1}' + $version + '${2}'))
		[IO.File]::WriteAllText($file, $new, (New-Object Text.UTF8Encoding($false)))
	}

	# Stamps the version, exports GAMEWEAVER_VERSION and returns the version.
	static [string] Set([string]$root, [string]$requested) {
		$version = [GwVersion]::Resolve($root, $requested)
		$old = [GwVersion]::RewriteManifest($root, $version)
		if ($old -ne $version) {
			[GwVersion]::RewriteLock($root, $old, $version)
		}
		$env:GAMEWEAVER_VERSION = $version
		return $version
	}
}
#endregion
