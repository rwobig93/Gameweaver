<#
.SYNOPSIS
Runs the Rust checks and builds that need the Windows MSVC toolchain.

.DESCRIPTION
Thin wrapper for the Windows runner jobs; the preflight (windows-preflight.ps1) must already
have run in the same process so cargo, cargo-nextest and the MSVC environment are available.

  lint   cargo clippy for the Windows target with warnings denied, so cfg(windows) code is checked
  test   cargo nextest (ci profile) for the Windows target; JUnit lands in target/nextest/ci/junit.xml
  build  cargo build of the gw-woven and gw-server binaries for -Target; fails when this
         development gw-server carries an update check address of a release
  sweep  prune old build output (cargo-sweep when installed, then target/ subtrees older than
         14 days) and cached tool versions the manifest no longer references

lint and test cover the whole workspace. If their runtime becomes a problem, set
$limitToWindowsCrates to $true to restrict them to the crates that hold cfg(windows) code.

.PARAMETER Task
lint, test, build or sweep.

.PARAMETER Target
Rust target triple for build. lint and test always use x86_64-pc-windows-msvc.

.EXAMPLE
./scripts/ci/rust-windows.ps1 -Task lint

.EXAMPLE
./scripts/ci/rust-windows.ps1 -Task build -Target aarch64-pc-windows-msvc

.NOTES
Author: Gameweaver contributors
Source: scripts/ci/rust-windows.ps1
Exit: 0 success; 1 a cargo command or the address check failed.
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $true)]
	[ValidateSet("lint", "test", "build", "sweep")]
	[string]$Task,

	[Parameter(Mandatory = $false)]
	[ValidateSet("x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc")]
	[string]$Target = "x86_64-pc-windows-msvc"
)

. (Join-Path $PSScriptRoot "../lib/common.ps1")

#region Classes
# Class bodies print with Write-Host because they cannot reference the Logger type from the
# dot-sourced helper at parse time.
class RustWindows {
	static [string] $CheckTarget = "x86_64-pc-windows-msvc"
	static [string[]] $WindowsCrates = @("gw-common", "gw-woven", "gw-shim", "gw-server", "gw-update", "gw-update-helper")
	static [string[]] $BuildPackages = @("gw-woven", "gw-server")
	static [int] $TargetMaxAgeDays = 14
	static [int] $SweepDays = 7
	# The update check addresses check_server_addresses (scripts/lib/publish.sh) knows.
	static [string[]] $UpdateAddressPaths = @(
		"/releases/latest/download/manifest-github.json",
		"/gameweaver-latest/stable/manifest.json",
		"/gameweaver-dryrun-latest/stable/manifest.json"
	)

	# Package selection for lint and test: the whole workspace, or the crates with cfg(windows) code.
	static [string[]] Scope([string]$root, [bool]$limit) {
		if (-not $limit) {
			return @("--workspace")
		}
		$arguments = @()
		foreach ($crate in [RustWindows]::WindowsCrates) {
			if (Test-Path (Join-Path $root "crates/$crate/Cargo.toml")) {
				$arguments += @("-p", $crate)
			}
		}
		return $arguments
	}

	static [void] Cargo([string[]]$arguments) {
		& cargo @arguments
		if ($LASTEXITCODE -ne 0) {
			throw "cargo $($arguments[0]) exited with code $LASTEXITCODE"
		}
	}

	static [void] Lint([string]$root, [bool]$limit) {
		$arguments = @("clippy", "--locked", "--target", [RustWindows]::CheckTarget) + [RustWindows]::Scope($root, $limit) + @("--all-targets", "--", "-D", "warnings")
		[RustWindows]::Cargo($arguments)
	}

	static [void] Test([string]$root, [bool]$limit) {
		$arguments = @("nextest", "run", "--locked", "--profile", "ci", "--target", [RustWindows]::CheckTarget, "--no-tests=pass") + [RustWindows]::Scope($root, $limit)
		[RustWindows]::Cargo($arguments)
	}

	# A development build has no update check address. One in the binary (a string literal in the
	# sources, or GW_UPDATE_MANIFEST_URL leaking in) would fail the release checks only after the merge.
	static [void] CheckNoUpdateAddress([string]$file) {
		if (-not (Test-Path -LiteralPath $file -PathType Leaf)) {
			throw "missing $file"
		}
		# Latin-1 keeps every byte as one character.
		$content = [System.Text.Encoding]::GetEncoding(28591).GetString([System.IO.File]::ReadAllBytes($file))
		foreach ($path in [RustWindows]::UpdateAddressPaths) {
			if ($content.IndexOf($path, [System.StringComparison]::Ordinal) -ge 0) {
				throw "$file carries an update check address it must not have (...$path)"
			}
		}
		Write-Host "[ ok ] $file carries no update check address" -ForegroundColor Green
	}

	static [void] Build([string]$target) {
		$arguments = @("build", "--locked", "--target", $target)
		foreach ($package in [RustWindows]::BuildPackages) {
			$arguments += @("-p", $package)
		}
		[RustWindows]::Cargo($arguments)
	}

	# Deletes direct children of target/ and of each target/<triple>/<profile> directory last
	# written more than TargetMaxAgeDays ago.
	static [void] PruneTarget([string]$root) {
		$target = Join-Path $root "target"
		if (-not (Test-Path $target)) {
			return
		}
		$cutoff = (Get-Date).AddDays(-[RustWindows]::TargetMaxAgeDays)
		$candidates = @(Get-ChildItem -Path $target -Directory)
		foreach ($triple in @($candidates)) {
			$candidates += @(Get-ChildItem -Path $triple.FullName -Directory -ErrorAction SilentlyContinue)
		}
		foreach ($dir in ($candidates | Where-Object { $_.LastWriteTime -lt $cutoff } | Sort-Object { $_.FullName.Length } -Descending)) {
			if (Test-Path $dir.FullName) {
				Write-Host "[info] removing $($dir.FullName)" -ForegroundColor Cyan
				Remove-Item -Path $dir.FullName -Recurse -Force -ErrorAction SilentlyContinue
			}
		}
	}

	static [void] Sweep([string]$root) {
		if ($null -ne (Get-Command cargo-sweep -ErrorAction SilentlyContinue)) {
			[RustWindows]::Cargo(@("sweep", "--time", [string][RustWindows]::SweepDays))
		} else {
			Write-Host "[skip] cargo-sweep is not installed" -ForegroundColor DarkGray
		}
		[RustWindows]::PruneTarget($root)
		& (Join-Path $root "scripts/ci/windows-preflight.ps1") -Prune
		if ($LASTEXITCODE -ne 0) {
			throw "tool cache prune failed"
		}
	}
}
#endregion

#region Script Execution
try {
	$root = [Repo]::Root()
	Set-Location $root
	[Shell]::Require("cargo")

	# Set to $true to restrict lint and test to the crates with cfg(windows) code.
	$limitToWindowsCrates = $false

	[Logger]::Info("rust-windows $Task")
	switch ($Task) {
		"lint" { [RustWindows]::Lint($root, $limitToWindowsCrates) }
		"test" { [RustWindows]::Test($root, $limitToWindowsCrates) }
		"build" {
			[RustWindows]::Build($Target)
			$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root "target" }
			[RustWindows]::CheckNoUpdateAddress((Join-Path $targetDir "$Target/debug/gw-server.exe"))
		}
		"sweep" { [RustWindows]::Sweep($root) }
	}
	[Logger]::Ok("rust-windows $Task passed")
	Exit 0
} catch {
	[Logger]::Fail($PSItem.ToString())
	Exit 1
}
#endregion
