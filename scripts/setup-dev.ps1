<#
.SYNOPSIS
Installs or validates the developer toolchain.

.DESCRIPTION
Idempotent; prints what it skipped. Mirrors scripts/setup-dev.sh.

.EXAMPLE
./scripts/setup-dev.ps1

.NOTES
Author: Gameweaver contributors
Source: scripts/setup-dev.ps1
#>
[CmdletBinding()]
param()

. (Join-Path $PSScriptRoot "lib/common.ps1")

#region Functions
# Pinned cargo tools; just and sqlx-cli are handled separately.
$script:tools = [ordered]@{
	"cargo-nextest" = "0.9.154"
	"cargo-deny" = "0.22.3"
	"cargo-llvm-cov" = "0.9.4"
	"git-cliff" = "2.14.2"
}

function Get-InstalledVersion([string]$name) {
	$list = [Shell]::Capture("cargo", @("install", "--list"))
	$match = [regex]::Match($list, "(?m)^$([regex]::Escape($name)) v([^ :]+)")
	if ($match.Success) {
		return $match.Groups[1].Value
	}
	return ""
}

function Install-Rust {
	[Shell]::Require("rustup")
	$channel = [regex]::Match((Get-Content "rust-toolchain.toml" -Raw), '(?m)^channel\s*=\s*"([^"]+)"').Groups[1].Value
	if ([Shell]::Capture("rustc", @("--version")) -like "rustc $channel *") {
		[Logger]::Skip("rust toolchain $channel already active")
	} else {
		[Logger]::Info("installing rust toolchain $channel")
		[Shell]::Run("rustup", @("toolchain", "install"))
	}
}

# Node is validated, not installed. The exact .node-version is preferred; any major at or above the engines minimum is accepted with a warning.
function Test-Node {
	[Shell]::Require("node")
	$wanted = (Get-Content ".node-version" -Raw).Trim()
	$actual = ([Shell]::Capture("node", @("--version"))).TrimStart("v")
	$minMajor = [int][regex]::Match((Get-Content "web/package.json" -Raw), '"node":\s*">=(\d+)').Groups[1].Value
	if ($actual -eq $wanted) {
		[Logger]::Skip("node $actual matches .node-version")
	} elseif ([int]$actual.Split(".")[0] -ge $minMajor) {
		[Logger]::Warn("node $actual differs from .node-version $wanted (engines >=$minMajor satisfied)")
	} else {
		throw "node $actual is below the required major $minMajor (.node-version $wanted)"
	}
}

# pnpm is provided by corepack from the packageManager field when available.
function Install-Pnpm {
	$wanted = [regex]::Match((Get-Content "web/package.json" -Raw), '"packageManager":\s*"pnpm@([^"]+)"').Groups[1].Value
	if ([Shell]::Has("corepack")) {
		[Logger]::Info("enabling pnpm via corepack")
		try {
			[Shell]::Run("corepack", @("enable", "pnpm"))
		} catch {
			[Logger]::Warn("corepack enable failed; continuing with the pnpm on PATH")
		}
	}
	[Shell]::Require("pnpm")
	Push-Location "web"
	try {
		$actual = [Shell]::Capture("pnpm", @("--version"))
	} finally {
		Pop-Location
	}
	if ($actual -eq $wanted) {
		[Logger]::Skip("pnpm $actual matches packageManager")
	} else {
		[Logger]::Warn("pnpm $actual differs from packageManager $wanted")
	}
}

function Install-CargoTools {
	[Shell]::Require("cargo")
	foreach ($name in $script:tools.Keys) {
		$version = $script:tools[$name]
		$current = Get-InstalledVersion $name
		if ($current -eq $version) {
			[Logger]::Skip("$name $version already installed")
		} else {
			[Logger]::Info("installing $name $version (installed: $current)")
			[Shell]::Run("cargo", @("install", "--locked", $name, "--version", $version))
		}
	}

	if (Get-InstalledVersion "just") {
		[Logger]::Skip("just already installed")
	} else {
		[Logger]::Info("installing just")
		[Shell]::Run("cargo", @("install", "--locked", "just"))
	}

	if (Get-InstalledVersion "sqlx-cli") {
		[Logger]::Skip("sqlx-cli already installed")
	} else {
		[Logger]::Info("installing sqlx-cli")
		[Shell]::Run("cargo", @("install", "--locked", "sqlx-cli", "--no-default-features", "--features", "sqlite,postgres,rustls"))
	}
}

function Install-Hooks {
	if ([Shell]::Capture("git", @("config", "--get", "core.hooksPath")) -eq ".githooks") {
		[Logger]::Skip("git hooks already configured")
	} else {
		[Logger]::Info("configuring git hooks")
		[Shell]::Run("git", @("config", "core.hooksPath", ".githooks"))
	}
}
#endregion

#region Script Execution
try {
	Set-Location ([Repo]::Root())
	Install-Rust
	Test-Node
	Install-Pnpm
	Install-CargoTools
	Install-Hooks
	[Logger]::Ok("dev environment ready")
} catch {
	[Logger]::Fail($PSItem.ToString())
	Exit 1
}
#endregion
