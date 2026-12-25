<#
.SYNOPSIS
Builds gameweaver-<component>-<version>-<target>.zip for a Windows release target.

.DESCRIPTION
Collects the release binaries, the update helper, the signature checker (gw-verify.exe) for the
target, the example configuration, LICENSE, a short README and the install and uninstall scripts
into one zip with a fixed entry order and timestamps, so the same inputs give the same bytes.

install.ps1 is stamped on its marked lines with the version, the download address, its fallback
and the package name, both release public keys and the SHA-256 and size of the Windows checker of both targets,
so the x64 and arm64 zips carry byte-identical scripts.

The server zip also carries the signed Woven bundle as woven-bundle\ (the manifest, its
signature and every file it lists). A missing bundle, a missing file the manifest lists, or a
listed file whose SHA-256 differs fails the build; with REQUIRE_SIGNED_BUNDLE=1 a bundle without
woven-bundle.json.minisig2 fails too.

Checkers are read from -VerifierDir as gw-verify-<target>.exe (or
gameweaver-verify-<version>-<target>.exe) for both x86_64-pc-windows-msvc and
aarch64-pc-windows-msvc.

.PARAMETER Component
server or woven.

.PARAMETER Target
x86_64-pc-windows-msvc or aarch64-pc-windows-msvc.

.PARAMETER Version
The release version, for example 1.2.3 or 1.2.3-rc.1.

.PARAMETER VerifierDir
Directory holding the Windows checkers of both targets.

.PARAMETER WovenBundle
Server only: the directory with woven-bundle.json, its signature and the listed files.

.PARAMETER BinDir
Directory with the release binaries; defaults to target\<Target>\release.

.PARAMETER OutDir
Where the zip is written; defaults to dist.

.PARAMETER LicensesFile
The generated THIRD_PARTY_LICENSES.md (scripts/ci/licenses.sh) shipped in the zip; defaults to
GW_THIRD_PARTY_LICENSES or dist\THIRD_PARTY_LICENSES.md under the repository root. A missing or
empty file fails the build.

.PARAMETER Package
Generic registry package name stamped into install.ps1: gameweaver, gameweaver-dev or
gameweaver-dryrun.

.PARAMETER RegistryUrl
Base URL of the generic package registry (https, no trailing slash) stamped into install.ps1;
defaults to GW_DOWNLOAD_BASE (a GitHub release download URL ending in /releases/download, used
only for the gameweaver package), else the GitLab API of the running pipeline. Without one the
script cannot download. When GW_DOWNLOAD_BASE is used, the generic registry (GW_REGISTRY_BASE,
else that of the running pipeline) is stamped as the fallback.

.PARAMETER KeyCurrentFile
The current release public key file; defaults to keys\release-signing.pub.

.PARAMETER KeyNextFile
The next release public key file; defaults to keys\release-signing-next.pub.

.EXAMPLE
.\scripts\ci\package-zip.ps1 -Component woven -Target x86_64-pc-windows-msvc -Version 1.0.0 -VerifierDir dist\verify

.NOTES
Author: Gameweaver contributors
Source: scripts/ci/package-zip.ps1
Env: SOURCE_DATE_EPOCH (entry timestamps), REQUIRE_SIGNED_BUNDLE, GW_THIRD_PARTY_LICENSES, GW_DOWNLOAD_BASE, GW_REGISTRY_BASE, CI_API_V4_URL, CI_PROJECT_ID.
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $true)]
	[ValidateSet("server", "woven")]
	[string]$Component,

	[Parameter(Mandatory = $true)]
	[ValidateSet("x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc")]
	[string]$Target,

	[Parameter(Mandatory = $true)]
	[ValidatePattern("^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$")]
	[string]$Version,

	[Parameter(Mandatory = $true)]
	[ValidateNotNullOrEmpty()]
	[string]$VerifierDir,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$WovenBundle,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$BinDir,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$OutDir = "dist",

	[Parameter(Mandatory = $false)]
	[ValidatePattern("^[a-z0-9-]+$")]
	[string]$Package = "gameweaver",

	[Parameter(Mandatory = $false)]
	[string]$RegistryUrl,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$KeyCurrentFile,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$KeyNextFile,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$LicensesFile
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
}

class Packager {
	static [string[]] $Targets = @("x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc")
	[string] $Root
	[string] $Component
	[string] $Target
	[string] $Version
	[string] $Staging

	Packager([string]$root, [string]$component, [string]$target, [string]$version, [string]$staging) {
		$this.Root = $root
		$this.Component = $component
		$this.Target = $target
		$this.Version = $version
		$this.Staging = $staging
	}

	static [string] Sha256([string]$path) {
		return (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
	}

	# The key line of a minisign public key file, never a comment.
	static [string] KeyLine([string]$path) {
		if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
			throw "public key file not found: $path"
		}
		$line = Get-Content -LiteralPath $path | Where-Object { $_.Trim() -and -not $_.StartsWith("untrusted comment:") } | Select-Object -First 1
		if (-not $line -or $line.Trim() -notmatch "^[A-Za-z0-9+/=]+$") {
			throw "$path holds no minisign public key line"
		}
		return $line.Trim()
	}

	# "<sha256>:<size>" of the checker of one target.
	[string] CheckerStamp([string]$verifierDir, [string]$target) {
		$candidates = @("gw-verify-$target.exe", "gameweaver-verify-$($this.Version)-$target.exe") | ForEach-Object { Join-Path $verifierDir $_ }
		$found = $candidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
		if (-not $found) {
			throw "no checker for $target in $verifierDir (looked for gw-verify-$target.exe)"
		}
		return "$([Packager]::Sha256($found)):$((Get-Item -LiteralPath $found).Length)"
	}

	[string] CheckerFile([string]$verifierDir) {
		$candidates = @("gw-verify-$($this.Target).exe", "gameweaver-verify-$($this.Version)-$($this.Target).exe") | ForEach-Object { Join-Path $verifierDir $_ }
		return ($candidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1)
	}

	# Replaces the quoted value on the line marked "# stamp:<name>"; the marker must occur once.
	static [string] Stamp([string]$text, [string]$name, [string]$value) {
		if ($value -notmatch '^[A-Za-z0-9+/=:._%@-]*$' -and $value -notmatch '^https://[A-Za-z0-9._~:/%+-]+$') {
			throw "refusing to stamp an unexpected value for $name"
		}
		$pattern = '(= ")[^"]*(" # stamp:' + [regex]::Escape($name) + '\r?$)'
		$found = [regex]::Matches($text, $pattern, [Text.RegularExpressions.RegexOptions]::Multiline)
		if ($found.Count -ne 1) {
			throw "install.ps1 has $($found.Count) lines marked stamp:$name, expected 1"
		}
		return [regex]::Replace($text, $pattern, { param($m) $m.Groups[1].Value + $value + $m.Groups[2].Value }, [Text.RegularExpressions.RegexOptions]::Multiline)
	}

	[string] StampedInstaller([hashtable]$values) {
		$text = [IO.File]::ReadAllText((Join-Path $this.Root "packaging\windows\install.ps1"))
		foreach ($name in $values.Keys) {
			$text = [Packager]::Stamp($text, $name, [string]$values[$name])
		}
		return $text
	}

	# The manifest, its signature and every listed file; each listed file must match its hash.
	static [void] CheckBundle([string]$bundle, [bool]$requireSigned) {
		if (-not $bundle -or -not (Test-Path -LiteralPath $bundle -PathType Container)) {
			throw "the server zip needs -WovenBundle, a directory with woven-bundle.json"
		}
		$manifestPath = Join-Path $bundle "woven-bundle.json"
		if (-not (Test-Path -LiteralPath $manifestPath)) {
			throw "$bundle holds no woven-bundle.json"
		}
		if ($requireSigned -and -not (Test-Path -LiteralPath (Join-Path $bundle "woven-bundle.json.minisig2"))) {
			throw "$bundle holds no woven-bundle.json.minisig2 and REQUIRE_SIGNED_BUNDLE is set"
		}
		$manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
		if ($manifest.scope -ne "woven-bundle") {
			throw "the bundle manifest scope is '$($manifest.scope)'"
		}
		foreach ($property in $manifest.artifacts.PSObject.Properties) {
			$entry = $property.Value
			if ($entry.url -notmatch "^[A-Za-z0-9._+-]+$") {
				throw "the bundle entry $($property.Name) has an unsafe file name"
			}
			$file = Join-Path $bundle $entry.url
			if (-not (Test-Path -LiteralPath $file -PathType Leaf)) {
				throw "the bundle lacks $($entry.url), listed as $($property.Name)"
			}
			if ((Get-Item -LiteralPath $file).Length -ne [int64]$entry.size -or [Packager]::Sha256($file) -ne $entry.sha256) {
				throw "$($entry.url) does not match the size and SHA-256 in the manifest"
			}
		}
	}

	# Writes entries in a fixed order with a fixed time. Each pair is the source file and the
	# name inside the zip.
	static [void] WriteZip([string]$zipPath, [object[]]$items, [DateTime]$time) {
		Add-Type -AssemblyName System.IO.Compression
		if (Test-Path -LiteralPath $zipPath) {
			Remove-Item -LiteralPath $zipPath
		}
		$sorted = New-Object System.Collections.Generic.List[object]
		$sorted.AddRange($items)
		$sorted.Sort([Comparison[object]] { param($a, $b) [string]::CompareOrdinal($a.Name, $b.Name) })
		$stream = [IO.File]::Open($zipPath, "CreateNew", "ReadWrite")
		$archive = New-Object IO.Compression.ZipArchive($stream, "Create")
		try {
			foreach ($item in $sorted) {
				$entry = $archive.CreateEntry($item.Name, "Optimal")
				$entry.LastWriteTime = [DateTimeOffset]$time
				$in = [IO.File]::OpenRead($item.Source)
				$out = $entry.Open()
				try {
					$in.CopyTo($out)
				} finally {
					$out.Dispose()
					$in.Dispose()
				}
			}
		} finally {
			$archive.Dispose()
			$stream.Dispose()
		}
	}
}

#endregion Classes

#region Script Execution

try {
	$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
	if (-not $BinDir) { $BinDir = Join-Path $root "target\$Target\release" }
	if (-not $KeyCurrentFile) { $KeyCurrentFile = Join-Path $root "keys\release-signing.pub" }
	if (-not $KeyNextFile) { $KeyNextFile = Join-Path $root "keys\release-signing-next.pub" }
	if (-not $LicensesFile) { $LicensesFile = if ($env:GW_THIRD_PARTY_LICENSES) { $env:GW_THIRD_PARTY_LICENSES } else { Join-Path $root "dist\THIRD_PARTY_LICENSES.md" } }
	# .NET file calls resolve relative paths against the process directory, not the PowerShell location.
	$BinDir = $PSCmdlet.SessionState.Path.GetUnresolvedProviderPathFromPSPath($BinDir)
	$VerifierDir = $PSCmdlet.SessionState.Path.GetUnresolvedProviderPathFromPSPath($VerifierDir)
	$OutDir = $PSCmdlet.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutDir)
	$KeyCurrentFile = $PSCmdlet.SessionState.Path.GetUnresolvedProviderPathFromPSPath($KeyCurrentFile)
	$KeyNextFile = $PSCmdlet.SessionState.Path.GetUnresolvedProviderPathFromPSPath($KeyNextFile)
	$LicensesFile = $PSCmdlet.SessionState.Path.GetUnresolvedProviderPathFromPSPath($LicensesFile)
	if ($WovenBundle) { $WovenBundle = $PSCmdlet.SessionState.Path.GetUnresolvedProviderPathFromPSPath($WovenBundle) }
	if (-not (Test-Path -LiteralPath $LicensesFile -PathType Leaf) -or (Get-Item -LiteralPath $LicensesFile).Length -eq 0) {
		throw "missing or empty $LicensesFile; generate it with scripts/ci/licenses.sh (the package:licenses job)"
	}
	$pipelineRegistry = ""
	if ($env:CI_API_V4_URL -and $env:CI_PROJECT_ID) {
		$pipelineRegistry = "$($env:CI_API_V4_URL)/projects/$($env:CI_PROJECT_ID)/packages/generic"
	}
	$fallback = ""
	# Snapshot and dry-run files are never published there, so only release packages take it.
	if (-not $RegistryUrl -and $env:GW_DOWNLOAD_BASE -and $Package -ceq "gameweaver") {
		$RegistryUrl = $env:GW_DOWNLOAD_BASE.TrimEnd("/")
		if ($RegistryUrl -cnotmatch "^https://[A-Za-z0-9.:/_~-]+/releases/download\z") {
			throw "GW_DOWNLOAD_BASE must be an https URL without credentials that ends in /releases/download"
		}
		$fallback = if ($env:GW_REGISTRY_BASE) { $env:GW_REGISTRY_BASE } else { $pipelineRegistry }
		$fallback = $fallback.TrimEnd("/")
		if ($fallback -and ($fallback -cnotmatch "^https://[A-Za-z0-9.:/_~-]+\z" -or $fallback -cmatch "/releases/download\z")) {
			throw "GW_REGISTRY_BASE is the fallback of GW_DOWNLOAD_BASE and must be a generic registry at an https URL without credentials"
		}
	}
	if (-not $RegistryUrl) {
		$RegistryUrl = $pipelineRegistry
	}
	$requireSigned = $env:REQUIRE_SIGNED_BUNDLE -eq "1"
	$epoch = if ($env:SOURCE_DATE_EPOCH) { [int64]$env:SOURCE_DATE_EPOCH } else { 315619200 }
	$time = [DateTimeOffset]::FromUnixTimeSeconds([Math]::Max($epoch, 315619200)).UtcDateTime

	$staging = Join-Path ([IO.Path]::GetTempPath()) ("gw-zip-" + [Guid]::NewGuid().ToString("N"))
	New-Item -ItemType Directory -Path $staging | Out-Null
	try {
		$packager = [Packager]::new($root, $Component, $Target, $Version, $staging)
		[Logger]::Info("Packaging $Component $Version for $Target")

		$binaries = @("gw-$Component.exe", "gw-update-helper.exe")
		if ($Component -eq "woven") {
			$binaries += "gw-shim.exe"
		}
		$items = New-Object System.Collections.Generic.List[object]
		foreach ($name in $binaries) {
			$source = Join-Path $BinDir $name
			if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
				throw "$name not found in $BinDir"
			}
			$items.Add([pscustomobject]@{ Name = $name; Source = $source })
		}

		$checker = $packager.CheckerFile($VerifierDir)
		if (-not $checker) {
			throw "no checker for $Target in $VerifierDir"
		}
		$items.Add([pscustomobject]@{ Name = "gw-verify.exe"; Source = $checker })

		$stamps = @{
			"version" = $Version
			"package" = $Package
			"fallback" = $fallback
			"key-current" = [Packager]::KeyLine($KeyCurrentFile)
			"key-next" = [Packager]::KeyLine($KeyNextFile)
		}
		if ($RegistryUrl) {
			$stamps["registry"] = $RegistryUrl.TrimEnd("/")
		}
		foreach ($t in [Packager]::Targets) {
			$stamps["verifier-$t"] = $packager.CheckerStamp($VerifierDir, $t)
		}
		$installer = Join-Path $staging "install.ps1"
		[IO.File]::WriteAllText($installer, $packager.StampedInstaller($stamps), (New-Object Text.UTF8Encoding($false)))
		$items.Add([pscustomobject]@{ Name = "install.ps1"; Source = $installer })
		$items.Add([pscustomobject]@{ Name = "uninstall.ps1"; Source = (Join-Path $root "packaging\windows\uninstall.ps1") })
		$items.Add([pscustomobject]@{ Name = "LICENSE"; Source = (Join-Path $root "LICENSE") })
		$items.Add([pscustomobject]@{ Name = "THIRD_PARTY_LICENSES.md"; Source = (Resolve-Path -LiteralPath $LicensesFile).Path })
		$example = if ($Component -eq "server") { "crates\gw-server\config\server.example.toml" } else { "crates\gw-woven\config\woven.example.toml" }
		$items.Add([pscustomobject]@{ Name = "$Component.example.toml"; Source = (Join-Path $root $example) })

		$readme = Join-Path $staging "README.txt"
		$title = if ($Component -eq "server") { "Gameweaver server" } else { "Gameweaver Woven" }
		Set-Content -LiteralPath $readme -Encoding ASCII -Value @(
			"$title $Version ($Target)",
			"",
			"Install: open an elevated PowerShell in this folder and run",
			"  .\install.ps1 -Component $Component -ZipPath <this zip>",
			"The script checks nothing about a zip you give it; download releases with the script",
			"alone (.\install.ps1 -Component $Component) to verify the release signature.",
			"Remove: .\uninstall.ps1 -Component $Component   (add -Purge to delete data)",
			"gw-verify.exe is only used while installing; it is never installed.",
			"Documentation: docs/user/install-$(if ($Component -eq 'server') { 'server-windows' } else { 'woven' }).md in the source repository."
		)
		$items.Add([pscustomobject]@{ Name = "README.txt"; Source = $readme })

		if ($Component -eq "server") {
			[Packager]::CheckBundle($WovenBundle, $requireSigned)
			$bundleRoot = (Resolve-Path -LiteralPath $WovenBundle).Path.TrimEnd("\")
			foreach ($file in Get-ChildItem -LiteralPath $bundleRoot -Recurse -File) {
				$relative = $file.FullName.Substring($bundleRoot.Length + 1).Replace("\", "/")
				$items.Add([pscustomobject]@{ Name = "woven-bundle/$relative"; Source = $file.FullName })
			}
		} elseif ($WovenBundle) {
			throw "-WovenBundle applies to the server zip only"
		}

		$null = New-Item -ItemType Directory -Force -Path $OutDir
		$zip = Join-Path (Resolve-Path -LiteralPath $OutDir).Path "gameweaver-$Component-$Version-$Target.zip"
		[Packager]::WriteZip($zip, $items.ToArray(), $time)
		[Logger]::Success("$zip  sha256 $([Packager]::Sha256($zip))")
	} finally {
		Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
	}
} catch {
	Write-Host "FAILURE: $($_.Exception.Message)" -ForegroundColor Red
	exit 1
}

#endregion Script Execution
