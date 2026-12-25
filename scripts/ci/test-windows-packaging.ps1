<#
.SYNOPSIS
Tests the Windows install script helpers and the zip packaging script without elevation.

.DESCRIPTION
Dot-sources packaging/windows/install.ps1 and checks its pure helpers (service SID, quoting, zip
confinement, certificate public-key hash, stamp placeholders, download URL layouts), then runs
scripts/ci/package-zip.ps1 against a fake release layout and checks the stamped script. When
openssl is on PATH it also starts a local TLS 1.3 server and checks that the pinned client
accepts the pinned certificate authority, refuses another pin and refuses a wrong host name, and
checks the redirect rules of release downloads and that the pinned client follows none.

Exit: 0 all checks passed; 1 a check failed.
Set GW_REQUIRE_TLS_CASES=1 to fail instead of skipping the pinned client cases when openssl is missing.

.EXAMPLE
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\ci\test-windows-packaging.ps1

.NOTES
Author: Gameweaver contributors
Source: scripts/ci/test-windows-packaging.ps1
#>
[CmdletBinding()]
param()

Set-StrictMode -Version 2.0
$ErrorActionPreference = "Stop"

#region Classes

class Check {
	static [int] $Failures = 0

	static [void] That([bool]$condition, [string]$name) {
		if ($condition) {
			Write-Host "PASS $name" -ForegroundColor Green
		} else {
			Write-Host "FAIL $name" -ForegroundColor Red
			[Check]::Failures++
		}
	}

	static [void] Throws([scriptblock]$action, [string]$pattern, [string]$name) {
		try {
			& $action
			[Check]::That($false, "$name (no error)")
		} catch {
			[Check]::That(($_.Exception.Message -match $pattern), "$name ($($_.Exception.Message))")
		}
	}
}

#endregion Classes

#region Script Execution

try {
	$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
	$install = Join-Path $root "packaging\windows\install.ps1"
	$work = Join-Path ([IO.Path]::GetTempPath()) ("gw-pkgtest-" + [Guid]::NewGuid().ToString("N"))
	New-Item -ItemType Directory -Path $work | Out-Null
	Remove-Item -Path "Env:GW_DOWNLOAD_BASE" -ErrorAction SilentlyContinue
	. $install -Component server

	[Native]::Load()

	[Check]::That(([Platform]::ServiceSid("TrustedInstaller") -eq "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"), "service SID matches the known TrustedInstaller value")
	[Check]::That(([Platform]::Quote('a b') -eq '"a b"'), "arguments with spaces are quoted")
	[Check]::That(([Platform]::Quote('say "hi"') -eq '"say \"hi\""'), "embedded quotes are escaped")
	[Check]::That(([Platform]::Quote('C:\dir\') -eq '"C:\dir\\"'), "a trailing backslash is doubled")
	[Check]::That(([Platform]::SemverOf("gw-server 1.2.3-rc.1") -eq "1.2.3-rc.1"), "the version is read from the version command")
	[Check]::That(-not [Stamp]::IsSet("@VERSION@"), "a placeholder is not a stamp")
	[Check]::That([Stamp]::IsSet("1.0.0"), "a value is a stamp")
	[Check]::That(([Platform]::RandomSecret(40).Length -eq 40), "generated secrets have the asked length")
	[Check]::That(([Platform]::InstallDirSddl("server") -match "A;OICI;0x1200a9;;;S-1-5-80-"), "the service gets read and execute on the install dir")
	[Check]::That(([Platform]::InstallDirSddl("server") -notmatch "0x1301bf"), "the service never gets write access to the install dir")

	$registry = [Stamp]::Registry
	$package_ = [Stamp]::Package
	[Stamp]::Package = "gameweaver"
	[Stamp]::Registry = "https://registry.example.test/packages/generic"
	[Check]::That(([Stamp]::Url("1.2.3", "a.zip") -ceq "https://registry.example.test/packages/generic/gameweaver/1.2.3/a.zip"), "a registry base takes the package and version segments")
	[Stamp]::Registry = "https://github.example.test/owner/repo/releases/download/"
	[Check]::That(([Stamp]::Url("1.2.3", "a.zip") -ceq "https://github.example.test/owner/repo/releases/download/v1.2.3/a.zip"), "a release download base takes the v<version> segment")
	[Stamp]::Registry = $registry
	[Stamp]::Package = $package_

	# The public client must leave redirects to DownloadPublic.
	$plain = [Native]::PlainClient()
	$flags = [Reflection.BindingFlags]"Instance, NonPublic"
	$field = @("handler", "_handler") | ForEach-Object { [Net.Http.HttpMessageInvoker].GetField($_, $flags) } | Where-Object { $_ } | Select-Object -First 1
	[Check]::That((-not $field.GetValue($plain).AllowAutoRedirect), "the public client does not follow redirects itself")
	[Check]::Throws({ [Native]::DownloadPublic($plain, "http://127.0.0.1:9/a", (Join-Path $work "plain.bin"), 1MB) }, "not https", "an http download address is refused")

	Add-Type -AssemblyName System.IO.Compression.FileSystem
	$evil = Join-Path $work "evil.zip"
	$archive = [IO.Compression.ZipFile]::Open($evil, "Create")
	$entry = $archive.CreateEntry("..\escaped.txt")
	$writer = New-Object IO.StreamWriter($entry.Open())
	$writer.Write("x")
	$writer.Dispose()
	$archive.Dispose()
	[Check]::Throws({ [Native]::Extract($evil, (Join-Path $work "out")) }, "outside its folder", "a zip entry outside the folder is refused")
	[Check]::That((-not (Test-Path (Join-Path $work "escaped.txt"))), "nothing was written outside the folder")

	$manifest = [pscustomobject]@{ artifacts = [pscustomobject]@{ "woven-zip-x" = [pscustomobject]@{ url = "a.zip"; sha256 = ("a" * 64); size = 3 }; "bad" = [pscustomobject]@{ url = "../a.zip"; sha256 = ("a" * 64); size = 3 } } }
	[Check]::That(([Manifest]::Entry($manifest, "woven-zip-x").url -eq "a.zip"), "a listed entry is returned")
	[Check]::Throws({ [Manifest]::Entry($manifest, "bad") }, "malformed", "an entry with a path in its file name is refused")
	[Check]::Throws({ [Manifest]::Entry($manifest, "missing") }, "lists no", "an unlisted key is refused")
	$file = Join-Path $work "a.zip"
	Set-Content -LiteralPath $file -Value "abc" -NoNewline
	[Check]::Throws({ [Manifest]::CheckFile([Manifest]::Entry($manifest, "woven-zip-x"), $file) }, "does not match", "a file with another hash is refused")

	# The NSIS setup gets the verified listing for its rollback seed, and only when both files exist.
	$listing = Join-Path $work "seed dir"
	New-Item -ItemType Directory -Path $listing | Out-Null
	$listingManifest = Join-Path $listing "woven-bundle.json"
	$listingSignature = Join-Path $listing "woven-bundle.json.minisig2"
	Set-Content -LiteralPath $listingManifest -Value "{}"
	Set-Content -LiteralPath $listingSignature -Value "sig"
	[Check]::That(((Get-NsisArguments -Manifest "" -Signature "") -eq "/S"), "the setup gets no seed switches without a verified listing")
	[Check]::That(((Get-NsisArguments -Manifest $listingManifest -Signature (Join-Path $listing "missing.minisig2")) -eq "/S"), "the setup gets no seed switches when the signature is missing")
	[Check]::That(((Get-NsisArguments -Manifest $listingManifest -Signature $listingSignature) -ceq ("/S /SEEDMANIFEST=`"$listingManifest`" /SEEDSIG=`"$listingSignature`"")), "the setup gets the quoted manifest and signature")
	$stub = Join-Path $work "stub setup.cmd"
	$recorded = Join-Path $work "recorded.txt"
	Set-Content -LiteralPath $stub -Value @("@echo off", "echo %*> `"$recorded`"", "exit /b 0")
	Install-NsisSetup -Path $stub -Manifest $listingManifest -Signature $listingSignature
	[Check]::That(((Get-Content -LiteralPath $recorded -Raw).Trim() -ceq ("/S /SEEDMANIFEST=`"$listingManifest`" /SEEDSIG=`"$listingSignature`"")), "the setup process receives the seed switches")
	[Check]::Throws({ Get-NsisArguments -Manifest "$listingManifest`"x" -Signature $listingSignature }, "quote", "a path with a quote is refused")

	# package-zip.ps1 against a fake release layout.
	$bin = Join-Path $work "bin"
	$verify = Join-Path $work "verify"
	$bundle = Join-Path $work "bundle"
	$out = Join-Path $work "dist"
	foreach ($dir in @($bin, $verify, $bundle)) { New-Item -ItemType Directory -Path $dir | Out-Null }
	foreach ($name in @("gw-server.exe", "gw-woven.exe", "gw-shim.exe", "gw-update-helper.exe")) { Set-Content -LiteralPath (Join-Path $bin $name) -Value "fake $name" }
	Set-Content -LiteralPath (Join-Path $verify "gw-verify-x86_64-pc-windows-msvc.exe") -Value "checker x64"
	Set-Content -LiteralPath (Join-Path $verify "gw-verify-aarch64-pc-windows-msvc.exe") -Value "checker arm64"
	$licenses = Join-Path $work "THIRD_PARTY_LICENSES.md"
	Set-Content -LiteralPath $licenses -Value "stand-in third-party licence inventory"
	Set-Content -LiteralPath (Join-Path $bundle "woven.zip") -Value "woven"
	$listed = @{ artifacts = @{ "woven-zip-x86_64-pc-windows-msvc" = @{ url = "woven.zip"; sha256 = ([Platform]::Sha256((Join-Path $bundle "woven.zip"))); size = (Get-Item (Join-Path $bundle "woven.zip")).Length } }; scope = "woven-bundle" }
	$listed | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $bundle "woven-bundle.json")
	$package = Join-Path $root "scripts\ci\package-zip.ps1"
	$run = {
		param([string[]]$extra, [hashtable]$environment)
		foreach ($key in $environment.Keys) { Set-Item -Path "Env:$key" -Value $environment[$key] }
		try {
			$null = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $package -Version 1.2.3 -VerifierDir $verify -BinDir $bin -OutDir $out -RegistryUrl "https://registry.example.test/packages/generic" -LicensesFile $licenses @extra 2>&1
			return $LASTEXITCODE
		} finally {
			foreach ($key in $environment.Keys) { Remove-Item -Path "Env:$key" -ErrorAction SilentlyContinue }
		}
	}
	[Check]::That(((& $run @("-Component", "woven", "-Target", "x86_64-pc-windows-msvc") @{}) -eq 0), "the Woven zip builds for x64")
	[Check]::That(((& $run @("-Component", "woven", "-Target", "aarch64-pc-windows-msvc") @{}) -eq 0), "the Woven zip builds for arm64")
	[Check]::That(((& $run @("-Component", "server", "-Target", "x86_64-pc-windows-msvc") @{}) -ne 0), "the server zip without a bundle fails")
	$realLicenses = $licenses
	$licenses = Join-Path $work "missing.md"
	[Check]::That(((& $run @("-Component", "woven", "-Target", "x86_64-pc-windows-msvc") @{}) -ne 0), "a zip without the licence inventory fails")
	$licenses = $realLicenses
	[Check]::That(((& $run @("-Component", "server", "-Target", "x86_64-pc-windows-msvc", "-WovenBundle", $bundle) @{}) -eq 0), "the server zip builds with a bundle")
	# Relative paths must resolve against the PowerShell location even when the process directory is elsewhere.
	$elsewhere = Join-Path $work "elsewhere"
	New-Item -ItemType Directory -Path $elsewhere | Out-Null
	$relativeOut = "relative-dist"
	$previousDirectory = [Environment]::CurrentDirectory
	try {
		[Environment]::CurrentDirectory = $elsewhere
		$relativeCommand = "Set-Location -LiteralPath '$work'; & '$package' -Component woven -Target x86_64-pc-windows-msvc -Version 1.2.3 -VerifierDir verify -BinDir bin -OutDir $relativeOut -RegistryUrl https://registry.example.test/packages/generic -LicensesFile THIRD_PARTY_LICENSES.md; exit `$LASTEXITCODE"
		$null = & powershell.exe -NoProfile -ExecutionPolicy Bypass -Command $relativeCommand 2>&1
		[Check]::That(($LASTEXITCODE -eq 0), "the Woven zip builds from relative paths")
	} finally {
		[Environment]::CurrentDirectory = $previousDirectory
	}
	[Check]::That((Test-Path -LiteralPath (Join-Path $work "$relativeOut\gameweaver-woven-1.2.3-x86_64-pc-windows-msvc.zip")), "the zip from relative paths lands under the PowerShell location")
	[Check]::That(((& $run @("-Component", "server", "-Target", "x86_64-pc-windows-msvc", "-WovenBundle", $bundle) @{ REQUIRE_SIGNED_BUNDLE = "1" }) -ne 0), "an unsigned bundle fails when a signed one is required")
	Set-Content -LiteralPath (Join-Path $bundle "woven.zip") -Value "tampered"
	[Check]::That(((& $run @("-Component", "server", "-Target", "x86_64-pc-windows-msvc", "-WovenBundle", $bundle) @{}) -ne 0), "a bundle file that differs from its manifest entry fails")
	Add-Type -AssemblyName System.IO.Compression.FileSystem
	$entries = [IO.Compression.ZipFile]::OpenRead((Join-Path $out "gameweaver-server-1.2.3-x86_64-pc-windows-msvc.zip"))
	$names = @($entries.Entries | ForEach-Object { $_.FullName })
	$entries.Dispose()
	foreach ($expected in @("gw-server.exe", "gw-update-helper.exe", "gw-verify.exe", "install.ps1", "uninstall.ps1", "LICENSE", "THIRD_PARTY_LICENSES.md", "server.example.toml", "woven-bundle/woven-bundle.json", "woven-bundle/woven.zip")) {
		[Check]::That(($names -contains $expected), "the server zip holds $expected")
	}
	function Read-Installer([string]$zipPath) {
		$zip = [IO.Compression.ZipFile]::OpenRead($zipPath)
		try {
			$reader = New-Object IO.StreamReader(($zip.GetEntry("install.ps1")).Open())
			return $reader.ReadToEnd()
		} finally { $zip.Dispose() }
	}
	$x64 = Read-Installer (Join-Path $out "gameweaver-woven-1.2.3-x86_64-pc-windows-msvc.zip")
	$arm = Read-Installer (Join-Path $out "gameweaver-woven-1.2.3-aarch64-pc-windows-msvc.zip")
	[Check]::That(($x64 -ceq $arm), "the x64 and arm64 zips carry the same install script")
	[Check]::That(($x64 -match '"1\.2\.3" # stamp:version'), "the version is stamped")
	[Check]::That(($x64 -match ('"' + [Platform]::Sha256((Join-Path $verify "gw-verify-aarch64-pc-windows-msvc.exe")) + ':\d+" # stamp:verifier-aarch64')), "the arm64 checker hash is stamped")
	[Check]::That(($x64 -match '"https://registry.example.test/packages/generic" # stamp:registry'), "the registry is stamped")
	[Check]::That(($x64 -notmatch '"@[A-Z_0-9]+@" # stamp:(?!registry)'), "every other marked line is stamped")

	# GW_DOWNLOAD_BASE stamps release packages that are given no registry address.
	$base = "https://github.example.test/owner/repo/releases/download"
	$build = {
		param([string]$packageName, [string]$downloadBase)
		$env:GW_DOWNLOAD_BASE = $downloadBase
		$previousPreference = $ErrorActionPreference
		$ErrorActionPreference = "Continue"
		try {
			$null = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $package -Component woven -Target x86_64-pc-windows-msvc -Version 1.2.4 -Package $packageName -VerifierDir $verify -BinDir $bin -OutDir $out -LicensesFile $licenses 2>&1
			return $LASTEXITCODE
		} finally {
			$ErrorActionPreference = $previousPreference
			Remove-Item -Path "Env:GW_DOWNLOAD_BASE"
		}
	}
	$built = Join-Path $out "gameweaver-woven-1.2.4-x86_64-pc-windows-msvc.zip"
	[Check]::That(((& $build "gameweaver" "$base/") -eq 0), "a release zip builds with a download base")
	[Check]::That(((Read-Installer $built) -cmatch ('"' + [regex]::Escape($base) + '" # stamp:registry')), "a release zip is stamped with the download base")
	[Check]::That(((& $build "gameweaver-dev" $base) -eq 0), "a snapshot zip builds with a download base set")
	[Check]::That(((Read-Installer $built) -notmatch [regex]::Escape($base)), "a snapshot zip does not take the download base")
	[Check]::That(((& $build "gameweaver" "http://github.example.test/owner/repo/releases/download") -ne 0), "an http download base is refused")
	[Check]::That(((& $build "gameweaver" "https://github.example.test/owner/repo/releases") -ne 0), "a download base that is not a release download URL is refused")

	# The stamped script accepts only the checker whose hash and size it carries.
	$stamped = Join-Path $work "stamped\install.ps1"
	New-Item -ItemType Directory -Path (Split-Path $stamped) | Out-Null
	[IO.File]::WriteAllText($stamped, $x64)
	$checkerCopy = Join-Path $work "stamped\gw-verify.exe"
	Copy-Item (Join-Path $verify "gw-verify-x86_64-pc-windows-msvc.exe") $checkerCopy
	$fake = Join-Path $work "stamped\fake.exe"
	Set-Content -LiteralPath $fake -Value "checker x6!"
	$probe = Join-Path $work "probe.ps1"
	Set-Content -LiteralPath $probe -Value @(
		'param([string]$Script, [string]$Good, [string]$Bad, [string]$Work)',
		'. $Script -Component woven',
		'$private = Join-Path $Work "private"',
		'New-Item -ItemType Directory -Path $private | Out-Null',
		'$target = "x86_64-pc-windows-msvc"',
		'if ([Platform]::Target() -ne $target) { "skip"; exit 0 }',
		'$accepted = [CheckerResolver]::new($private, $Work, $Good, "").Resolve($false)',
		'"accepted:" + $accepted.Kind',
		'try { [void][CheckerResolver]::new($private, $Work, $Bad, "").Resolve($false); "bad:accepted" } catch { "bad:refused" }'
	)
	$answer = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $probe -Script $stamped -Good $checkerCopy -Bad $fake -Work (Join-Path $work "stamped") 2>&1
	if ($answer -contains "skip") {
		Write-Host "SKIP the checker hash probe is for x64 hosts"
	} else {
		[Check]::That(($answer -contains "accepted:gw-verify"), "a checker with the stamped hash and size is accepted")
		[Check]::That(($answer -contains "bad:refused"), "a checker with another hash is refused")
	}

	# Git's usr\bin openssl first: a native Windows build reads the canned responses below in text
	# mode and sends them with bare line feeds, which .NET refuses.
	$git = Join-Path $env:ProgramFiles "Git\usr\bin\openssl.exe"
	$openssl = if (Test-Path $git) { Get-Item $git } else { Get-Command openssl.exe -ErrorAction SilentlyContinue }
	if ($openssl) {
		$exe = if ($openssl -is [Management.Automation.ApplicationInfo]) { $openssl.Source } else { $openssl.FullName }
		$pki = Join-Path $work "pki"
		New-Item -ItemType Directory -Path $pki | Out-Null
		$ErrorActionPreference = "Continue"
		$at = { param([string]$name) Join-Path $pki $name }
		& $exe req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout (& $at ca.key) -out (& $at ca.pem) -days 2 -subj "/CN=Test CA" -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=keyCertSign" 2>$null
		& $exe req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout (& $at leaf.key) -out (& $at leaf.csr) -subj "/CN=localhost" 2>$null
		Set-Content -LiteralPath (& $at ext.cnf) -Value "subjectAltName=DNS:localhost`nbasicConstraints=CA:FALSE"
		& $exe x509 -req -in (& $at leaf.csr) -CA (& $at ca.pem) -CAkey (& $at ca.key) -CAcreateserial -out (& $at leaf.pem) -days 2 -extfile (& $at ext.cnf) 2>$null
		# cmd.exe pipes the raw DER bytes; a PowerShell pipeline would re-encode them.
		$line = cmd.exe /c "`"$exe`" x509 -in `"$(& $at ca.pem)`" -pubkey -noout | `"$exe`" pkey -pubin -outform der | `"$exe`" dgst -sha256 -hex"
		$expected = ($line -replace "^.*= ", "").Trim()
		$der = [Convert]::FromBase64String(((Get-Content (& $at ca.pem)) -notmatch "-----" -join ""))
		[Check]::That(([Native]::SpkiSha256($der) -eq $expected), "the public key hash matches openssl")
		$port = 18000 + (Get-Random -Maximum 1000)
		$info = New-Object Diagnostics.ProcessStartInfo
		$info.FileName = $exe
		$info.Arguments = "s_server -accept $port -cert `"$(& $at leaf.pem)`" -key `"$(& $at leaf.key)`" -cert_chain `"$(& $at ca.pem)`" -tls1_3 -www -quiet"
		$info.UseShellExecute = $false
		$info.CreateNoWindow = $true
		$info.RedirectStandardError = $true
		$info.RedirectStandardOutput = $true
		$listener = [Diagnostics.Process]::Start($info)
		try {
			Start-Sleep -Milliseconds 800
			$good = [Native]::PinnedClient($expected)
			$other = [Native]::PinnedClient(("0" * 64))
			$out = Join-Path $work "answer.txt"
			$status = 0
			$connected = $true
			try {
				$status = [Native]::Download($good, "https://localhost:$port/", $out, 1MB, "")
			} catch {
				$connected = $false
				Write-Host "NOTE the pinned client could not connect: $($_.Exception.GetBaseException().Message)"
			}
			[Check]::That($connected -and $status -eq 200, "the client reaches a TLS 1.3 server whose CA matches the pin")
			$refused = $false
			try { [void][Native]::Download($other, "https://localhost:$port/", (Join-Path $work "x.txt"), 1MB, "") } catch { $refused = $true }
			[Check]::That($refused, "a different pin is refused")
			$mismatch = $false
			try { [void][Native]::Download($good, "https://127.0.0.1:$port/", (Join-Path $work "y.txt"), 1MB, "") } catch { $mismatch = $true }
			[Check]::That($mismatch, "a host name that is not in the certificate is refused")
		} finally {
			if (-not $listener.HasExited) { $listener.Kill() }
			$listener.Dispose()
		}

		# Canned responses; -HTTP sends each file as it is.
		$hops = Join-Path $work "redirects"
		New-Item -ItemType Directory -Path (Join-Path $hops "woven\v1\install\files") | Out-Null
		$redirectPort = $port + 1000
		$url = "https://localhost:$redirectPort"
		$respond = { param([string]$name, [string]$text) [IO.File]::WriteAllText((Join-Path $hops $name), $text) }
		$redirect = { param([string]$name, [string]$location) & $respond $name "HTTP/1.0 302 Found`r`nLocation: $location`r`n`r`n" }
		& $respond "ok" "HTTP/1.0 200 OK`r`n`r`npayload"
		& $redirect "hop-1" "$url/ok"
		foreach ($n in 2..6) { & $redirect "hop-$n" "$url/hop-$($n - 1)" }
		& $redirect "relative" "ok"
		& $redirect "to-http" "http://localhost:$redirectPort/ok"
		& $redirect "woven\v1\install\files\moved" "$url/ok"
		$info.Arguments = "s_server -accept $redirectPort -cert `"$(& $at leaf.pem)`" -key `"$(& $at leaf.key)`" -cert_chain `"$(& $at ca.pem)`" -tls1_3 -HTTP -quiet"
		$info.WorkingDirectory = $hops
		$listener = [Diagnostics.Process]::Start($info)
		try {
			Start-Sleep -Milliseconds 800
			$client = [Native]::PinnedClient($expected)
			$get = {
				param([string]$name, [int64]$limit)
				$target = Join-Path $work "got-$name"
				Remove-Item -LiteralPath $target -ErrorAction SilentlyContinue
				$status = [Native]::DownloadPublic($client, "$url/$name", $target, $limit)
				return "$status $(Get-Content -LiteralPath $target -Raw)"
			}
			foreach ($case in @(@("hop-1", "a redirect is followed"), @("relative", "a relative redirect is followed"), @("hop-5", "five redirects are followed"))) {
				$answer = try { & $get $case[0] 1MB } catch { $_.Exception.Message }
				[Check]::That(($answer -ceq "200 payload"), "$($case[1]) ($answer)")
			}
			[Check]::Throws({ & $get "hop-6" 1MB }, "more than 5 times", "a sixth redirect is refused")
			[Check]::Throws({ & $get "to-http" 1MB }, "not https", "a redirect to http is refused")
			[Check]::Throws({ & $get "hop-1" 3 }, "larger than", "the size limit holds after a redirect")

			$unfollowed = Join-Path $work "unfollowed"
			$status = [Native]::Download($client, "$url/hop-1", $unfollowed, 1MB, "token")
			[Check]::That(($status -eq 302 -and -not (Test-Path -LiteralPath $unfollowed)), "the pinned client follows no redirect ($status)")
			$session = [ServerSession]::new($url, $expected, "token")
			[Check]::Throws({ $session.Fetch("moved", (Join-Path $work "moved"), 1MB) }, "HTTP 302", "a server download refuses a redirect")
		} finally {
			if (-not $listener.HasExited) { $listener.Kill() }
			$listener.Dispose()
		}
	} else {
		Write-Host "SKIP openssl is not available; the pinned client was not exercised"
	}
} catch {
	Write-Host "FAIL $($_.Exception.Message)" -ForegroundColor Red
	[Check]::Failures++
} finally {
	if ($work -and (Test-Path -LiteralPath $work)) {
		Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
	}
}
if ([Check]::Failures -gt 0) {
	exit 1
}
exit 0

#endregion Script Execution
