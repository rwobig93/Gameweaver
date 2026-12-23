<#
.SYNOPSIS
Builds the Windows release binaries for one MSVC target and copies them to dist\<target>\.

.DESCRIPTION
The preflight (windows-preflight.ps1) must already have run in the same process with the rust,
msvc-x64 and msvc-arm64 tools (plus cargo-auditable, and aws-lc-rs for aarch64) so cargo, the MSVC
environment and clang-cl or nasm are on PATH.

Stamps the version (Cargo.toml and Cargo.lock in the working tree only), then builds gw-server,
gw-woven, gw-shim, gw-update-helper and gw-verify with the chosen cargo profile and --locked.
gw-server embeds web\dist, so the web:build artifact must be present; the build refuses to
continue without a valid web\dist\build-id.txt. cargo auditable embeds the dependency list in
each binary.

Also copies gw-verify.exe to dist\gw-verify-<target>.exe, where package-zip.ps1 -VerifierDir dist
looks for the checker of each target. The stamped version goes to
dist\windows-version.txt for the packaging job.

After the build it checks that aws-lc was compiled without CPU jitter entropy and prints each
file's size and SHA-256. On an x64 runner for the x64 target it also checks that gw-woven version
prints the stamped version and that gw-verify keys prints both release key IDs.

.PARAMETER Target
x86_64-pc-windows-msvc or aarch64-pc-windows-msvc.

.PARAMETER Version
Version to stamp. Default: $env:GW_VERSION, the first line of the VERSION file in the repository
root, or 0.0.0-dev+<short commit>.

.PARAMETER Plain
Use plain cargo build instead of cargo auditable build.

.PARAMETER BuildProfile
Cargo profile: dist (default, thin LTO, 16 codegen units, releases) or snapshot (workspace crates at opt-level 1,
no LTO, develop snapshots).

.EXAMPLE
./scripts/ci/build-windows.ps1 -Target x86_64-pc-windows-msvc -Version 1.0.0

.NOTES
Author: Gameweaver contributors
Source: scripts/ci/build-windows.ps1
Env: GW_VERSION, SOURCE_DATE_EPOCH (default: commit time of HEAD). RUSTFLAGS is replaced by the
path remapping flags so builds do not depend on the checkout, cargo home or rustup home location.
Exit: 0 built and checked; 1 a build or check failed.
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $true)]
	[ValidateSet("x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc")]
	[string]$Target,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Version,

	[Parameter(Mandatory = $false)]
	[switch]$Plain,

	[Parameter(Mandatory = $false)]
	[ValidateSet("dist", "snapshot")]
	[string]$BuildProfile = "dist"
)

. (Join-Path $PSScriptRoot "../lib/common.ps1")

#region Classes
# Class bodies cannot reference the helper types from the dot-sourced file at parse time, so they
# only use cmdlets and native commands; the script body wires the helpers in.
class WindowsBuild {
	static [string[]] $Packages = @("gw-server", "gw-woven", "gw-shim", "gw-update-helper", "gw-verify")
	static [string] $NativeTarget = "x86_64-pc-windows-msvc"

	static [void] CheckWebBundle([string]$root) {
		$file = Join-Path $root "web/dist/build-id.txt"
		if (-not (Test-Path -LiteralPath $file -PathType Leaf)) {
			throw "$file is missing: the web:build artifact must be present"
		}
		if ((Get-Content -LiteralPath $file -Raw).Trim() -notmatch "^[A-Za-z0-9._-]{1,64}$") {
			throw "$file holds an invalid build id"
		}
	}

	# Path remapping flags, joined with the unit separator cargo reads from CARGO_ENCODED_RUSTFLAGS
	# so paths with spaces survive.
	static [string] RemapFlags([string]$root) {
		$flags = @("--remap-path-prefix=$root=/build")
		foreach ($pair in @(@($env:CARGO_HOME, "/cargo"), @($env:RUSTUP_HOME, "/rustup"))) {
			$path = $pair[0]
			if ($path -and -not $path.StartsWith($root, [StringComparison]::OrdinalIgnoreCase)) {
				$flags += "--remap-path-prefix=$path=$($pair[1])"
			}
		}
		return ($flags -join [string][char]0x1f)
	}

	static [void] Cargo([string[]]$arguments) {
		& cargo @arguments | Out-Host
		if ($LASTEXITCODE -ne 0) {
			throw "cargo $($arguments -join ' ') exited with code $LASTEXITCODE"
		}
	}

	static [void] Build([string]$target, [string]$buildProfile, [bool]$plain) {
		$arguments = @("build", "--profile", $buildProfile, "--locked", "--target", $target)
		if (-not $plain) {
			$arguments = @("auditable") + $arguments
		}
		foreach ($package in [WindowsBuild]::Packages) {
			$arguments += @("-p", $package)
		}
		[WindowsBuild]::Cargo($arguments)
	}

	static [string] Collect([string]$root, [string]$target, [string]$buildProfile) {
		$profileDir = Join-Path $root "target/$target/$buildProfile"
		$out = Join-Path $root "dist/$target"
		if (Test-Path -LiteralPath $out) {
			Remove-Item -LiteralPath $out -Recurse -Force
		}
		New-Item -ItemType Directory -Path $out | Out-Null
		foreach ($package in [WindowsBuild]::Packages) {
			$source = Join-Path $profileDir "$package.exe"
			if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
				throw "build produced no $source"
			}
			Copy-Item -LiteralPath $source -Destination (Join-Path $out "$package.exe")
		}
		Copy-Item -LiteralPath (Join-Path $out "gw-verify.exe") -Destination (Join-Path $root "dist/gw-verify-$target.exe") -Force
		[IO.File]::WriteAllText((Join-Path $root "dist/windows-version.txt"), $env:GAMEWEAVER_VERSION + "`n", (New-Object Text.UTF8Encoding($false)))
		return $out
	}

	# aws-lc's CPU jitter entropy sources would be objects under a jitterentropy directory.
	static [void] CheckNoJitterEntropy([string]$root, [string]$target, [string]$buildProfile) {
		$buildDir = Join-Path $root "target/$target/$buildProfile/build"
		$found = Get-ChildItem -LiteralPath $buildDir -Recurse -Filter "*jitterentropy*" -ErrorAction SilentlyContinue |
			Where-Object { $_.FullName -like "*aws-lc-sys*" } | Select-Object -First 1
		if ($found) {
			throw "aws-lc was built with CPU jitter entropy: $($found.FullName)"
		}
	}

	static [string] Run([string]$exe, [string[]]$arguments) {
		$output = (& $exe @arguments 2>&1 | Out-String).Trim()
		if ($LASTEXITCODE -ne 0) {
			throw "$exe $($arguments -join ' ') exited with code $LASTEXITCODE`n$output"
		}
		return $output
	}
}
#endregion

#region Script Execution
try {
	$root = [Repo]::Root()
	Set-Location $root
	[Shell]::Require("cargo")
	[Shell]::Require("git")
	if (-not $Plain) {
		[Shell]::Require("cargo-auditable")
	}

	[WindowsBuild]::CheckWebBundle($root)
	$stamped = [GwVersion]::Set($root, $Version)
	[Logger]::Ok("version $stamped")

	if (-not $env:SOURCE_DATE_EPOCH) {
		$env:SOURCE_DATE_EPOCH = [Shell]::Capture("git", @("log", "-1", "--format=%ct"))
	}
	Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
	$env:CARGO_ENCODED_RUSTFLAGS = [WindowsBuild]::RemapFlags($root)
	# aws-lc compiles its bundled sources and without CPU jitter entropy (also set in
	# .cargo/config.toml, repeated so a build started outside the repository root behaves the same).
	$env:AWS_LC_SYS_USE_SYSTEM = "0"
	$env:AWS_LC_SYS_NO_JITTER_ENTROPY = "1"

	[Logger]::Info("cargo build ($BuildProfile profile, $Target)")
	[WindowsBuild]::Build($Target, $BuildProfile, [bool]$Plain)
	$out = [WindowsBuild]::Collect($root, $Target, $BuildProfile)
	[WindowsBuild]::CheckNoJitterEntropy($root, $Target, $BuildProfile)

	foreach ($package in [WindowsBuild]::Packages) {
		$file = Join-Path $out "$package.exe"
		$size = (Get-Item -LiteralPath $file).Length
		$hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
		[Logger]::Info(("{0,-20} {1,10} bytes  sha256 {2}" -f "$package.exe", $size, $hash))
	}

	if ($Target -eq [WindowsBuild]::NativeTarget -and $env:PROCESSOR_ARCHITECTURE -eq "AMD64") {
		$got = [WindowsBuild]::Run((Join-Path $out "gw-woven.exe"), @("version"))
		if ($got -ne "gw-woven $stamped") {
			throw "gw-woven version printed '$got', expected 'gw-woven $stamped'"
		}
		[Logger]::Ok($got)
		$keys = [WindowsBuild]::Run((Join-Path $out "gw-verify.exe"), @("keys"))
		Write-Host $keys
		if (@($keys -split "\r?\n" | Where-Object { $_ -match "^(current|next) [0-9A-F]{16}$" }).Count -ne 2) {
			throw "gw-verify keys did not print both release key IDs"
		}
	} else {
		[Logger]::Skip("not running $Target binaries on a $($env:PROCESSOR_ARCHITECTURE) runner")
	}

	[Logger]::Ok("built $Target into $out")
	Exit 0
} catch {
	[Logger]::Fail($PSItem.ToString())
	Exit 1
}
#endregion
