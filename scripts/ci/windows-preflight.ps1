<#
.SYNOPSIS
Installs the pinned CI tools a Windows job needs into a per-account cache and puts them on PATH.

.DESCRIPTION
Reads scripts/ci/windows-tools.psd1 (tools, URL templates, SHA256 per architecture) and the pins in
ci/tool-versions.env, .node-version, web/package.json and rust-toolchain.toml.

Fast path: when the stamp in GW_TOOLS_DIR matches the current inputs and every requested tool is
already cached, the tool directories are prepended to PATH and the script returns without
spawning any process.

Slow path: each missing tool is downloaded to a temporary directory, its SHA256 is verified
against the hash pinned in the psd1 before anything is extracted, then it is extracted and moved
to GW_TOOLS_DIR\<tool>\<version>. Rust is ensured through rustup (toolchain, components and the
two Windows MSVC targets). MSVC build tools are detect-only: installing Visual Studio components
needs elevation, so a missing component fails with the command the owner runs once.

The script never installs machine-wide, never edits the system PATH and never runs a downloaded
installer. PATH and RUSTUP_TOOLCHAIN changes apply to the current process, so invoke the script
with & or the call operator and not in a child process. Compatible with Windows PowerShell 5.1.

Exit: 0 all requested tools available; 1 a tool is missing, a hash did not match, or an install failed.

.PARAMETER Require
Tools or features to ensure, separated by commas or spaces. Tools: rust, msvc-x64, msvc-arm64,
node, pnpm, pwsh, cargo-nextest, cargo-auditable, llvm, cmake, nasm. Feature: aws-lc-rs (llvm,
nasm). Defaults to $env:PREFLIGHT_TOOLS.

.PARAMETER Check
Report what is missing without downloading or installing; exits 1 when anything is missing.

.PARAMETER Prune
Remove cached tool versions the manifest no longer references, then exit.

.PARAMETER ToolsDir
Tool cache root. Defaults to $env:GW_TOOLS_DIR, then $env:LOCALAPPDATA\gameweaver-ci\tools.

.PARAMETER ManifestPath
Alternative manifest, for testing. Defaults to windows-tools.psd1 next to this script.

.EXAMPLE
./scripts/ci/windows-preflight.ps1 -Require "rust msvc-x64 cargo-nextest"

.EXAMPLE
./scripts/ci/windows-preflight.ps1 -Require node,pnpm -Check

.NOTES
Author: Gameweaver contributors
Source: scripts/ci/windows-preflight.ps1
Env: GW_TOOLS_DIR, PREFLIGHT_TOOLS. The tool cache is per runner account and shared by every
project that runs as that account.
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[string[]]$Require = @($env:PREFLIGHT_TOOLS),

	[Parameter(Mandatory = $false)]
	[switch]$Check,

	[Parameter(Mandatory = $false)]
	[switch]$Prune,

	[Parameter(Mandatory = $false)]
	[string]$ToolsDir = $env:GW_TOOLS_DIR,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$ManifestPath = (Join-Path $PSScriptRoot "windows-tools.psd1")
)

. (Join-Path $PSScriptRoot "../lib/common.ps1")

#region Classes
# Classes cannot reference the Logger type from the dot-sourced helper at parse time, so
# the preflight prints through its own method.
class Preflight {
	[string]$Root
	[string]$ToolsDir
	[string]$Arch
	[object[]]$Tools
	[bool]$CheckOnly
	[System.Collections.Generic.List[object]]$Rows
	[System.Collections.Generic.List[string]]$Failures
	[hashtable]$EnvPins

	Preflight([string]$root, [string]$toolsDir, [string]$manifestPath, [bool]$checkOnly) {
		$this.Root = $root
		$this.ToolsDir = $toolsDir
		$this.CheckOnly = $checkOnly
		$this.Rows = New-Object "System.Collections.Generic.List[object]"
		$this.Failures = New-Object "System.Collections.Generic.List[string]"
		$this.Tools = @((Import-PowerShellDataFile -Path $manifestPath).Tools)
		$this.Arch = [Preflight]::DetectArch()
		$this.EnvPins = [Preflight]::ReadEnvFile((Join-Path $root "ci/tool-versions.env"))
		[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
	}

	static [void] Say([string]$level, [string]$message) {
		$colors = @{ info = "Cyan"; ok = "Green"; skip = "DarkGray"; warn = "Yellow"; fail = "Red" }
		Write-Host ("[{0,-4}] {1}" -f $level, $message) -ForegroundColor $colors[$level]
	}

	static [string] DetectArch() {
		$raw = $env:PROCESSOR_ARCHITEW6432
		if ([string]::IsNullOrEmpty($raw)) {
			$raw = $env:PROCESSOR_ARCHITECTURE
		}
		switch ($raw) {
			"AMD64" { return "x64" }
			"ARM64" { return "arm64" }
		}
		throw "unsupported processor architecture '$raw'"
	}

	static [hashtable] ReadEnvFile([string]$path) {
		$pins = @{}
		foreach ($line in (Get-Content -Path $path)) {
			$match = [regex]::Match($line, "^\s*([A-Z0-9_]+)=(\S+)\s*$")
			if ($match.Success) {
				$pins[$match.Groups[1].Value] = $match.Groups[2].Value
			}
		}
		return $pins
	}

	static [string] FileSha256([string]$path) {
		$sha = [System.Security.Cryptography.SHA256]::Create()
		$stream = [System.IO.File]::OpenRead($path)
		try {
			return ([BitConverter]::ToString($sha.ComputeHash($stream)) -replace "-", "").ToLowerInvariant()
		} finally {
			$stream.Dispose()
			$sha.Dispose()
		}
	}

	static [string] FirstVersion([string]$text) {
		# Prefer major.minor.patch; some tools (nasm) print only major.minor.
		foreach ($pattern in @("\d+\.\d+\.\d+", "\d+\.\d+")) {
			$match = [regex]::Match($text, $pattern)
			if ($match.Success) {
				return $match.Value
			}
		}
		return ""
	}

	[string] ReadRepoFile([string]$relative) {
		return [System.IO.File]::ReadAllText((Join-Path $this.Root $relative))
	}

	# Inputs whose change forces a full verification of the cache.
	[string] Stamp([string]$manifestPath) {
		$parts = @(
			[System.IO.File]::ReadAllText($manifestPath),
			$this.ReadRepoFile("ci/tool-versions.env"),
			$this.ReadRepoFile("rust-toolchain.toml"),
			$this.ReadRepoFile(".node-version"),
			([regex]::Match($this.ReadRepoFile("web/package.json"), '"packageManager"\s*:\s*"[^"]*"').Value),
			$this.Arch
		)
		$bytes = [System.Text.Encoding]::UTF8.GetBytes(($parts -join "`n--`n"))
		$sha = [System.Security.Cryptography.SHA256]::Create()
		try {
			return ([BitConverter]::ToString($sha.ComputeHash($bytes)) -replace "-", "").ToLowerInvariant()
		} finally {
			$sha.Dispose()
		}
	}

	#region Selection
	[object[]] Resolve([string[]]$requested) {
		$names = @()
		foreach ($item in $requested) {
			$names += @($item -split "[,\s]+" | Where-Object { $_ })
		}
		$selected = New-Object "System.Collections.Generic.List[object]"
		foreach ($name in $names) {
			$hits = @($this.Tools | Where-Object { $_.Name -eq $name -or $_.RequiredIf -eq $name })
			if ($hits.Count -eq 0) {
				throw "unknown tool or feature '$name'; known tools: $((($this.Tools | ForEach-Object { $_.Name }) -join ', '))"
			}
			foreach ($tool in $hits) {
				if (-not $selected.Contains($tool)) {
					$selected.Add($tool)
				}
			}
		}
		return $selected.ToArray()
	}

	[string] Wanted([object]$tool) {
		if ($tool.Kind -eq "vs") {
			return [string]$tool.Component
		}
		$source = [string]$tool.VersionSource
		if ($source -eq "psd1") {
			return [string]$tool.Version
		}
		if ($source -eq "toolchain") {
			return [regex]::Match($this.ReadRepoFile("rust-toolchain.toml"), '(?m)^channel\s*=\s*"([^"]+)"').Groups[1].Value
		}
		if ($source.StartsWith("env:")) {
			$key = $source.Substring(4)
			if (-not $this.EnvPins.ContainsKey($key)) {
				throw "ci/tool-versions.env has no $key for $($tool.Name)"
			}
			return $this.EnvPins[$key]
		}
		if ($source.StartsWith("file:")) {
			return ($this.ReadRepoFile($source.Substring(5)).Trim()).TrimStart("v")
		}
		if ($source.StartsWith("packagemanager:")) {
			$manager = $source.Substring(15)
			$match = [regex]::Match($this.ReadRepoFile("web/package.json"), '"packageManager"\s*:\s*"' + [regex]::Escape($manager) + '@([^"+]+)')
			if (-not $match.Success) {
				throw "web/package.json packageManager does not pin $manager"
			}
			return $match.Groups[1].Value
		}
		throw "tool $($tool.Name) has an unknown VersionSource '$source'"
	}
	#endregion

	#region Paths
	[string] InstallDir([object]$tool, [string]$version) {
		return Join-Path (Join-Path $this.ToolsDir $tool.Name) $version
	}

	[string] RustupHome() {
		if ($env:RUSTUP_HOME) {
			return $env:RUSTUP_HOME
		}
		return Join-Path $env:USERPROFILE ".rustup"
	}

	# Toolchain directory without spawning rustup, or empty when not installed.
	[string] RustToolchainDir([string]$channel) {
		$parent = Join-Path $this.RustupHome() "toolchains"
		if (-not (Test-Path $parent)) {
			return ""
		}
		$found = Get-ChildItem -Path $parent -Directory -Filter "$channel-*" | Select-Object -First 1
		if ($found) {
			return $found.FullName
		}
		return ""
	}

	[string] VsMarker([object]$tool) {
		return Join-Path (Join-Path $this.ToolsDir $tool.Name) "install-path.txt"
	}
	#endregion

	#region Fast path
	# Cheap presence check with no process spawned.
	[bool] IsCached([object]$tool) {
		$version = $this.Wanted($tool)
		switch ($tool.Kind) {
			"rustup" {
				$dir = $this.RustToolchainDir($version)
				if (-not $dir) {
					return $false
				}
				foreach ($target in $tool.Targets) {
					if (-not (Test-Path (Join-Path $dir "lib/rustlib/$target"))) {
						return $false
					}
				}
				foreach ($component in $tool.Components) {
					$driver = $(if ($component -eq "clippy") { "clippy-driver.exe" } else { "$component.exe" })
					if (-not (Test-Path (Join-Path $dir "bin/$driver"))) {
						return $false
					}
				}
				return $true
			}
			"vs" {
				$marker = $this.VsMarker($tool)
				if (-not (Test-Path $marker)) {
					return $false
				}
				$path = (Get-Content -Path $marker -TotalCount 1)
				return [bool]$path -and (Test-Path (Join-Path $path "VC"))
			}
			default {
				return (Test-Path (Join-Path $this.InstallDir($tool, $version) $tool.Probe))
			}
		}
		return $false
	}

	[void] AddToPath([object]$tool) {
		if ($tool.Kind -eq "rustup") {
			$env:RUSTUP_TOOLCHAIN = $this.Wanted($tool)
			return
		}
		if ($tool.Kind -ne "zip" -and $tool.Kind -ne "tarxz") {
			return
		}
		$base = $this.InstallDir($tool, $this.Wanted($tool))
		foreach ($relative in $tool.PathDirs) {
			$dir = [System.IO.Path]::GetFullPath((Join-Path $base $relative))
			if (($env:PATH -split ";") -notcontains $dir) {
				$env:PATH = "$dir;$($env:PATH)"
			}
		}
	}
	#endregion

	#region Slow path
	[void] AddRow([string]$tool, [string]$wanted, [string]$found, [string]$action) {
		$this.Rows.Add([pscustomobject]@{ Tool = $tool; Wanted = $wanted; Found = $found; Action = $action })
	}

	# Version printed by the tool, or the wanted version for tools whose probe prints none.
	[string] ProbeVersion([object]$tool, [string]$exe, [string]$wanted) {
		try {
			$output = & $exe @($tool.ProbeArgs) 2>$null | Out-String
			if ($LASTEXITCODE -ne 0) {
				return ""
			}
			if ($tool.ProbePrintsVersion -eq $false) {
				return $wanted
			}
			return [Preflight]::FirstVersion($output)
		} catch {
			return ""
		}
	}

	[void] Ensure([object]$tool) {
		$wanted = $this.Wanted($tool)
		try {
			switch ($tool.Kind) {
				"rustup" { $this.EnsureRust($tool, $wanted) }
				"vs" { $this.EnsureVs($tool) }
				default { $this.EnsureArchive($tool, $wanted) }
			}
		} catch {
			$message = $PSItem.ToString()
			$this.Failures.Add("$($tool.Name): $message")
			$this.AddRow($tool.Name, $wanted, "-", "FAILED")
			[Preflight]::Say("fail", "$($tool.Name): $message")
		}
	}

	[void] EnsureArchive([object]$tool, [string]$version) {
		$dir = $this.InstallDir($tool, $version)
		$exe = Join-Path $dir $tool.Probe
		if (Test-Path $exe) {
			$found = $this.ProbeVersion($tool, $exe, $version)
			$this.AddRow($tool.Name, $version, $(if ($found) { $found } else { $version }), "cached")
			return
		}
		if (-not $tool.Sha256.ContainsKey($version)) {
			throw "no pinned SHA256 for $($tool.Name) $version in windows-tools.psd1; add the publisher hash for this version"
		}
		$expected = [string]$tool.Sha256[$version][$this.Arch]
		if ([string]::IsNullOrEmpty($expected)) {
			throw "no pinned SHA256 for $($tool.Name) $version on $($this.Arch) in windows-tools.psd1"
		}
		if ($this.CheckOnly) {
			$this.AddRow($tool.Name, $version, "-", "missing (check only)")
			$this.Failures.Add("$($tool.Name) $version is not installed")
			return
		}

		$url = ([string]$tool.Url).Replace("{version}", $version).Replace("{arch}", [string]$tool.Arch[$this.Arch])
		$work = Join-Path $this.ToolsDir (".tmp/" + [guid]::NewGuid().ToString("N"))
		New-Item -ItemType Directory -Path $work -Force | Out-Null
		try {
			$archive = Join-Path $work "download"
			[Preflight]::Say("info", "downloading $($tool.Name) $version")
			$this.Download($url, $archive)
			$actual = [Preflight]::FileSha256($archive)
			if ($actual -ne $expected.ToLowerInvariant()) {
				throw "SHA256 mismatch for $url (expected $expected, got $actual); nothing was extracted"
			}
			$staging = Join-Path $work "extract"
			New-Item -ItemType Directory -Path $staging | Out-Null
			$this.Extract([string]$tool.Kind, $archive, $staging)

			$source = $staging
			if ($tool.StripRoot) {
				$children = @(Get-ChildItem -Path $staging -Force)
				if ($children.Count -ne 1 -or -not $children[0].PSIsContainer) {
					throw "expected a single top-level directory in the $($tool.Name) archive"
				}
				$source = $children[0].FullName
			}
			if (-not (Test-Path (Join-Path $source $tool.Probe))) {
				throw "archive for $($tool.Name) $version has no $($tool.Probe)"
			}

			New-Item -ItemType Directory -Path (Split-Path $dir -Parent) -Force | Out-Null
			if (Test-Path $dir) {
				[Preflight]::Say("skip", "$($tool.Name) $version was installed concurrently")
			} else {
				Move-Item -Path $source -Destination $dir
			}
		} finally {
			Remove-Item -Path $work -Recurse -Force -ErrorAction SilentlyContinue
		}
		$found = $this.ProbeVersion($tool, $exe, $version)
		if (-not $found) {
			Remove-Item -Path $dir -Recurse -Force -ErrorAction SilentlyContinue
			throw "$($tool.Name) $version installed but '$($tool.Probe)' does not run on this machine"
		}
		$this.AddRow($tool.Name, $version, $found, "installed")
	}

	[void] Download([string]$url, [string]$path) {
		$previous = $global:ProgressPreference
		$global:ProgressPreference = "SilentlyContinue"
		try {
			for ($attempt = 1; $attempt -le 3; $attempt++) {
				try {
					Invoke-WebRequest -Uri $url -OutFile $path -UseBasicParsing
					return
				} catch {
					if ($attempt -eq 3) {
						throw "download failed for $url : $($PSItem.ToString())"
					}
					Start-Sleep -Seconds (5 * $attempt)
				}
			}
		} finally {
			$global:ProgressPreference = $previous
		}
	}

	[void] Extract([string]$kind, [string]$archive, [string]$destination) {
		if ($kind -eq "zip") {
			Add-Type -AssemblyName System.IO.Compression.FileSystem
			$zipFile = [type]"System.IO.Compression.ZipFile"
			$zipFile::ExtractToDirectory($archive, $destination)
			return
		}
		$tar = Join-Path $env:SystemRoot "System32\tar.exe"
		if (-not (Test-Path $tar)) {
			throw "tar.exe not found at $tar; it ships with Windows 10 1803 and later"
		}
		& $tar -xf $archive -C $destination
		if ($LASTEXITCODE -ne 0) {
			throw "tar exited with code $LASTEXITCODE"
		}
	}

	[void] EnsureRust([object]$tool, [string]$channel) {
		if ($null -eq (Get-Command rustup -ErrorAction SilentlyContinue)) {
			throw "rustup is not on PATH; install Rust on the runner account (https://rustup.rs)"
		}
		$missing = New-Object "System.Collections.Generic.List[string]"
		$haveToolchain = [bool]$this.RustToolchainDir($channel)
		$installedTargets = @()
		$installedComponents = @()
		if ($haveToolchain) {
			$installedTargets = @(& rustup target list --installed --toolchain $channel 2>$null)
			$installedComponents = @(& rustup component list --installed --toolchain $channel 2>$null)
		}
		foreach ($target in $tool.Targets) {
			if ($installedTargets -notcontains $target) {
				$missing.Add($target)
			}
		}
		foreach ($component in $tool.Components) {
			if (-not ($installedComponents | Where-Object { $_ -like "$component-*" })) {
				$missing.Add($component)
			}
		}
		$action = "cached"
		if (-not $haveToolchain -or $missing.Count -gt 0) {
			if ($this.CheckOnly) {
				$this.AddRow($tool.Name, $channel, "-", "missing (check only)")
				$this.Failures.Add("rust $channel is missing: toolchain or $($missing -join ', ')")
				return
			}
			if (-not $haveToolchain) {
				$arguments = @("toolchain", "install", $channel, "--profile", "minimal", "--no-self-update")
				foreach ($component in $tool.Components) {
					$arguments += @("--component", $component)
				}
				foreach ($target in $tool.Targets) {
					$arguments += @("--target", $target)
				}
				& rustup @arguments | Out-Host
				if ($LASTEXITCODE -ne 0) {
					throw "rustup toolchain install $channel failed (exit $LASTEXITCODE)"
				}
			} else {
				foreach ($target in $tool.Targets) {
					if ($installedTargets -notcontains $target) {
						& rustup target add $target --toolchain $channel | Out-Host
						if ($LASTEXITCODE -ne 0) {
							throw "rustup target add $target failed (exit $LASTEXITCODE)"
						}
					}
				}
				foreach ($component in $tool.Components) {
					if (-not ($installedComponents | Where-Object { $_ -like "$component-*" })) {
						& rustup component add $component --toolchain $channel | Out-Host
						if ($LASTEXITCODE -ne 0) {
							throw "rustup component add $component failed (exit $LASTEXITCODE)"
						}
					}
				}
			}
			$action = "installed"
		}
		# Selecting the toolchain by name keeps rustup from reading rust-toolchain.toml and
		# downloading its Linux targets.
		$env:RUSTUP_TOOLCHAIN = $channel
		$found = [Preflight]::FirstVersion(((& rustc --version 2>$null) | Out-String))
		$this.AddRow($tool.Name, $channel, "$found ($($tool.Targets -join ', '))", $action)
	}

	[void] EnsureVs([object]$tool) {
		$vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
		if (-not (Test-Path $vswhere)) {
			throw "vswhere.exe not found; install the Visual Studio Build Tools (https://aka.ms/vs/stable/vs_buildtools.exe) with --add $($tool.Component)"
		}
		$path = (& $vswhere -latest -products * -requires $tool.Component -property installationPath | Select-Object -First 1)
		if (-not $path) {
			# Existing installs are changed through the installer that vswhere ships with.
			$existing = (& $vswhere -latest -products * -property installationPath | Select-Object -First 1)
			$setup = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\setup.exe"
			$hint = "run once as an administrator: & $setup modify --installPath $existing --add $($tool.Component) --includeRecommended --passive --norestart" +
				" (or open the Visual Studio Installer, Modify, and tick the component)"
			throw "$($tool.Component) is not installed; $hint"
		}
		$markerDir = Join-Path $this.ToolsDir $tool.Name
		if (-not $this.CheckOnly) {
			New-Item -ItemType Directory -Path $markerDir -Force | Out-Null
			Set-Content -Path $this.VsMarker($tool) -Value $path -Encoding ASCII
		}
		$this.AddRow($tool.Name, $tool.Component, "present", "detected")
	}
	#endregion

	#region Prune
	# Removes cached versions that no manifest tool references, and stale staging directories.
	[void] PruneCache() {
		$tmp = Join-Path $this.ToolsDir ".tmp"
		if (Test-Path $tmp) {
			Get-ChildItem -Path $tmp -Directory | Where-Object { $_.LastWriteTime -lt (Get-Date).AddDays(-1) } |
				ForEach-Object { Remove-Item -Path $_.FullName -Recurse -Force -ErrorAction SilentlyContinue }
		}
		if (-not (Test-Path $this.ToolsDir)) {
			return
		}
		$known = @{}
		foreach ($tool in $this.Tools) {
			if ($tool.Kind -eq "zip" -or $tool.Kind -eq "tarxz") {
				$known[$tool.Name] = $this.Wanted($tool)
			}
		}
		foreach ($nameDir in (Get-ChildItem -Path $this.ToolsDir -Directory | Where-Object { -not $_.Name.StartsWith(".") })) {
			if ($nameDir.Name -eq "msvc-x64" -or $nameDir.Name -eq "msvc-arm64") {
				continue
			}
			if (-not $known.ContainsKey($nameDir.Name)) {
				[Preflight]::Say("info", "removing unreferenced tool $($nameDir.Name)")
				Remove-Item -Path $nameDir.FullName -Recurse -Force
				continue
			}
			foreach ($versionDir in (Get-ChildItem -Path $nameDir.FullName -Directory)) {
				if ($versionDir.Name -ne $known[$nameDir.Name]) {
					[Preflight]::Say("info", "removing $($nameDir.Name) $($versionDir.Name)")
					Remove-Item -Path $versionDir.FullName -Recurse -Force
				}
			}
		}
	}
	#endregion
}
#endregion

#region Script Execution
try {
	$start = Get-Date
	$root = [Repo]::Root()
	if ([string]::IsNullOrEmpty($ToolsDir)) {
		$base = $(if ($env:LOCALAPPDATA) { $env:LOCALAPPDATA } else { $env:USERPROFILE })
		$ToolsDir = Join-Path $base "gameweaver-ci\tools"
	}
	$ToolsDir = $PSCmdlet.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ToolsDir)
	$ManifestPath = $PSCmdlet.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ManifestPath)
	$env:GW_TOOLS_DIR = $ToolsDir

	$preflight = [Preflight]::new($root, $ToolsDir, $ManifestPath, $Check.IsPresent)
	if ($Prune) {
		$preflight.PruneCache()
		[Logger]::Ok("pruned $ToolsDir")
		Exit 0
	}

	$selected = $preflight.Resolve($Require)
	if ($selected.Count -eq 0) {
		[Logger]::Skip("no tools requested")
		Exit 0
	}

	$stampFile = Join-Path $ToolsDir ".stamp"
	$stamp = $preflight.Stamp($ManifestPath)
	$fast = (Test-Path $stampFile) -and ((Get-Content -Path $stampFile -TotalCount 1) -eq $stamp)
	if ($fast) {
		foreach ($tool in $selected) {
			if (-not $preflight.IsCached($tool)) {
				$fast = $false
				break
			}
		}
	}

	if ($fast) {
		foreach ($tool in $selected) {
			$preflight.AddToPath($tool)
		}
		$names = ($selected | ForEach-Object { $_.Name }) -join ", "
		$elapsed = [math]::Round(((Get-Date) - $start).TotalSeconds, 2)
		[Logger]::Ok("preflight cached ($names) in ${elapsed}s")
		Exit 0
	}

	[Logger]::Info("tool cache $ToolsDir (arch $($preflight.Arch))")
	foreach ($tool in $selected) {
		$preflight.Ensure($tool)
		if ($preflight.Failures.Count -eq 0) {
			$preflight.AddToPath($tool)
		}
	}

	($preflight.Rows | Format-Table -AutoSize | Out-String -Width 200).TrimEnd() | Write-Host
	if ($preflight.Failures.Count -gt 0) {
		throw "preflight failed:`n  $($preflight.Failures -join "`n  ")"
	}
	if (-not $Check) {
		New-Item -ItemType Directory -Path $ToolsDir -Force | Out-Null
		Set-Content -Path $stampFile -Value $stamp -Encoding ASCII
	}
	$elapsed = [math]::Round(((Get-Date) - $start).TotalSeconds, 1)
	[Logger]::Ok("preflight complete in ${elapsed}s")
	Exit 0
} catch {
	[Logger]::Fail($PSItem.ToString())
	Exit 1
}
#endregion
