<#
.SYNOPSIS
Builds the gw-testkit tls_smoke binary for the Windows release targets and runs the x64 build.

.DESCRIPTION
Toolchain smoke test for the TLS crypto provider and the bundled SQLite on the Windows runner.
The preflight (windows-preflight.ps1) must already have run in the same process with the rust,
msvc-x64, msvc-arm64 and aws-lc-rs tools so cargo, clang-cl and nasm are on PATH.

Each target is built with cargo build --locked. The x86_64 binary is run and must exit 0; the
aarch64 binary is built only, because the runner is x64.

.PARAMETER Target
Rust target triples to build. Defaults to both Windows MSVC release targets.

.EXAMPLE
./scripts/ci/tls-smoke.ps1

.EXAMPLE
./scripts/ci/tls-smoke.ps1 -Target x86_64-pc-windows-msvc

.NOTES
Author: Gameweaver contributors
Source: scripts/ci/tls-smoke.ps1
Env: AWS_LC_SYS_USE_SYSTEM=0 and AWS_LC_SYS_PREBUILT_NASM=0 are set by the CI job so aws-lc-sys
compiles its bundled sources and assembles with NASM instead of using prebuilt objects.
Exit: 0 every build (and the x64 run) passed; 1 otherwise.
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateSet("x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc")]
	[string[]]$Target = @("x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc")
)

. (Join-Path $PSScriptRoot "../lib/common.ps1")

#region Classes
# Class bodies cannot reference the Shell type from the dot-sourced helper at parse time, so
# they check native exit codes themselves. Out-Host shows native output, which a [void] method
# would otherwise discard.
class TlsSmoke {
	static [string] $RunnableTarget = "x86_64-pc-windows-msvc"

	static [void] Build([string]$target) {
		& cargo build --locked -p gw-testkit --bin tls_smoke --target $target | Out-Host
		if ($LASTEXITCODE -ne 0) {
			throw "cargo build for $target exited with code $LASTEXITCODE"
		}
	}

	static [void] Run([string]$root, [string]$target) {
		$binary = Join-Path $root "target/$target/debug/tls_smoke.exe"
		& $binary | Out-Host
		if ($LASTEXITCODE -ne 0) {
			throw "tls_smoke for $target exited with code $LASTEXITCODE"
		}
	}
}
#endregion

#region Script Execution
try {
	$root = [Repo]::Root()
	Set-Location $root
	[Shell]::Require("cargo")

	foreach ($triple in $Target) {
		[Logger]::Info("cargo build tls_smoke for $triple")
		[TlsSmoke]::Build($triple)
		if ($triple -eq [TlsSmoke]::RunnableTarget) {
			[Logger]::Info("running tls_smoke for $triple")
			[TlsSmoke]::Run($root, $triple)
		} else {
			[Logger]::Skip("not running $triple on an x64 runner")
		}
	}
	[Logger]::Ok("tls smoke passed for $($Target -join ', ')")
	Exit 0
} catch {
	[Logger]::Fail($PSItem.ToString())
	Exit 1
}
#endregion
