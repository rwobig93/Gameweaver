<#
.SYNOPSIS
Installs, upgrades or removes the Gameweaver server or Woven (the host service) from the release zip.

.DESCRIPTION
Run from an elevated Windows PowerShell 5.1 or PowerShell 7 prompt. Installs below
%ProgramFiles%\Gameweaver\<Component>, registers the Windows service, and keeps configuration,
data and (for Woven) running game servers on upgrade.

Verification is fail closed. The release zip comes from the stamped download address (GitHub
releases or a package registry; redirects are followed only to https, at most five) with its
SHA256SUMS and SHA256SUMS.minisig2. When that address gives no usable answer (no connection, a
timeout, a broken transfer or an HTTP error), all of them are fetched again from the stamped
fallback address; a failed check (certificate, signature, hash, size, redirect) stops the
install instead. The signature is checked with the release's own checker
(gw-verify.exe, whose SHA-256 and size are stamped into this script) or with minisign 2.0 or
newer, and then the zip is compared with its line in SHA256SUMS. A zip given with -ZipPath is
installed as given, without a signature check, unless -BundleManifest names a signed
woven-bundle.json that lists it.

Server mode (-Component woven with -Server) installs Woven from a Gameweaver server. The server
certificate authority is pinned by -CaSha256 before the enrollment token is sent; the token is
only ever sent to a server that passed the pin. The bundle manifest is verified with the checker
before any file from it is installed.

Release mode with enrollment (-Component woven with -Enroll) installs from the release as above
and then enrolls the host. The token is asked for first, then the server's certificate authority
is checked against -CaSha256, and only then is anything downloaded. Windows below build 20348
(Windows 10, Server 2019) has no TLS 1.3, so that early check is skipped there; Woven uses its
own TLS library and checks the pin itself before it sends the token.

.PARAMETER Component
server or woven.

.PARAMETER Version
Release to download; defaults to the version stamped into this script. The checker always comes
from this script's own release.

.PARAMETER ZipPath
Install this local zip instead of downloading one.

.PARAMETER InstallerPath
Install this local NSIS setup instead of downloading one (server mode offline use, -Kind nsis).

.PARAMETER BundleManifest
A woven-bundle.json whose signature is checked, and which must list the file given with
-ZipPath or -InstallerPath (offline use).

.PARAMETER Verifier
A gw-verify.exe to use; it must match the SHA-256 stamped into this script.

.PARAMETER Minisign
A minisign.exe 2.0 or newer, used when no matching checker is available.

.PARAMETER Uninstall
Remove the component through uninstall.ps1 next to this script.

.PARAMETER Purge
With -Uninstall: also delete data, configuration and the accounts the installer created.

.PARAMETER Force
With -Uninstall: stop running game servers without asking.

.PARAMETER Server
Woven only: the server to install from, https://host:port (the Woven listener).

.PARAMETER Enroll
Woven only: install from the release, then enroll with this server, https://host:port. Not
with -Server.

.PARAMETER RegistryBase
Download the release files from this https address instead of the stamped ones; it is then the
only source.

.PARAMETER CaSha256
Woven only: the SHA-256 of the server certificate authority's public key shown with the token.

.PARAMETER Kind
Woven only, server mode: zip (default) or nsis.

.PARAMETER NoEnroll
Server mode: install only, do not enroll. Not with -Enroll.

.PARAMETER Yes
Do not ask for confirmation.

.PARAMETER OpenFirewall
Server only: add a Windows Firewall rule for the Woven listener port without asking.

.EXAMPLE
.\install.ps1 -Component server

.EXAMPLE
.\install.ps1 -Component woven -ZipPath .\gameweaver-woven-1.0.0-x86_64-pc-windows-msvc.zip

.EXAMPLE
.\install.ps1 -Component woven -Server https://gw.example.test:7443 -CaSha256 <fingerprint>

.EXAMPLE
.\install.ps1 -Component woven -Enroll https://gw.example.test:7443 -CaSha256 <fingerprint>

.NOTES
Author: Gameweaver contributors
Source: packaging/windows/install.ps1
Env: GW_ENROLL_TOKEN (-Server and -Enroll; the token is never a parameter).
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $true)]
	[ValidateSet("server", "woven")]
	[string]$Component,

	[Parameter(Mandatory = $false)]
	[ValidatePattern("^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$")]
	[string]$Version,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$ZipPath,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$InstallerPath,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$BundleManifest,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Verifier,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Minisign,

	[Parameter(Mandatory = $false)]
	[switch]$Uninstall,

	[Parameter(Mandatory = $false)]
	[switch]$Purge,

	[Parameter(Mandatory = $false)]
	[switch]$Force,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Server,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Enroll,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$RegistryBase,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$CaSha256,

	[Parameter(Mandatory = $false)]
	[ValidateSet("zip", "nsis")]
	[string]$Kind = "zip",

	[Parameter(Mandatory = $false)]
	[switch]$NoEnroll,

	[Parameter(Mandatory = $false)]
	[switch]$Yes,

	[Parameter(Mandatory = $false)]
	[switch]$OpenFirewall
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

#region Classes

# Written at packaging time (scripts/ci/package-zip.ps1), one value per marked line. An
# unstamped script (the repository copy) has no checker hashes and cannot use a registry.
class Stamp {
	static [string] $Version = "@VERSION@" # stamp:version
	static [string] $Package = "@PACKAGE@" # stamp:package
	static [string] $Registry = "@REGISTRY@" # stamp:registry
	static [string] $Fallback = "@FALLBACK@" # stamp:fallback
	static [string] $KeyCurrent = "@KEY_CURRENT@" # stamp:key-current
	static [string] $KeyNext = "@KEY_NEXT@" # stamp:key-next
	static [string] $VerifierX64 = "@VERIFIER_X64@" # stamp:verifier-x86_64-pc-windows-msvc
	static [string] $VerifierArm64 = "@VERIFIER_ARM64@" # stamp:verifier-aarch64-pc-windows-msvc

	static [bool] IsSet([string]$value) {
		return -not ($value -match "^@[A-Z0-9_]+@$")
	}

	# The download address and, when one is stamped, the fallback.
	static [string[]] Bases() {
		$bases = @([Stamp]::Registry)
		if ([Stamp]::Fallback -and [Stamp]::IsSet([Stamp]::Fallback)) {
			$bases += [Stamp]::Fallback
		}
		return $bases
	}

	# A base ending in /releases/download is GitHub releases (tag v<version>, no package
	# segment); any other base is a generic package registry.
	static [string] Url([string]$base, [string]$version, [string]$name) {
		$root = $base.TrimEnd("/")
		if ($root -cmatch "/releases/download$") {
			return "$root/v$version/$name"
		}
		return "$root/$([Stamp]::Package)/$version/$name"
	}

	# "sha256hex:size" of the checker for target, or $null when unstamped.
	static [object] Checker([string]$target) {
		$raw = if ($target -eq "aarch64-pc-windows-msvc") { [Stamp]::VerifierArm64 } else { [Stamp]::VerifierX64 }
		if (-not [Stamp]::IsSet($raw) -or $raw -notmatch "^([0-9a-f]{64}):([0-9]+)$") {
			return $null
		}
		return [pscustomobject]@{ Sha256 = $Matches[1]; Size = [int64]$Matches[2] }
	}
}

class Logger {
	static [void] Info([string]$message) {
		Write-Host $message -ForegroundColor Cyan
	}

	static [void] Success([string]$message) {
		Write-Host $message -ForegroundColor Green
	}

	static [void] Warn([string]$message) {
		Write-Host "WARNING: $message" -ForegroundColor Yellow
	}

	static [void] Debug([string]$message) {
		Write-Host $message -ForegroundColor DarkGray
	}
}

class Platform {
	static [bool] IsElevated() {
		$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
		return ([Security.Principal.WindowsPrincipal]$identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
	}

	static [string] Target() {
		$arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
		switch ($arch) {
			"AMD64" { return "x86_64-pc-windows-msvc" }
			"ARM64" { return "aarch64-pc-windows-msvc" }
		}
		throw "unsupported processor architecture '$arch'; x64 and arm64 are supported"
	}

	# Schannel speaks TLS 1.3 from Windows Server 2022 (build 20348) and Windows 11 on.
	static [bool] HasTls13([Version]$version) {
		return $version.Major -gt 10 -or ($version.Major -eq 10 -and $version.Build -ge 20348)
	}

	static [string] ProgramFiles() {
		$dir = if ($env:ProgramW6432) { $env:ProgramW6432 } else { $env:ProgramFiles }
		return Join-Path $dir "Gameweaver"
	}

	static [string] ProgramData() {
		return Join-Path $env:ProgramData "Gameweaver"
	}

	static [string] InstallDir([string]$component) {
		return Join-Path ([Platform]::ProgramFiles()) ([Platform]::Title($component))
	}

	static [string] Title([string]$component) {
		return $component.Substring(0, 1).ToUpperInvariant() + $component.Substring(1)
	}

	static [string] ServiceName([string]$component) {
		return "Gameweaver" + [Platform]::Title($component)
	}

	# S-1-5-80-<SHA-1 of the upper-cased UTF-16LE name as five little-endian uint32>.
	static [string] ServiceSid([string]$name) {
		$bytes = [Text.Encoding]::Unicode.GetBytes($name.ToUpperInvariant())
		$sha1 = [Security.Cryptography.SHA1]::Create()
		$digest = $sha1.ComputeHash($bytes)
		$parts = 0..4 | ForEach-Object { [BitConverter]::ToUInt32($digest, 4 * $_) }
		return "S-1-5-80-" + ($parts -join "-")
	}

	# The install dir: read and execute for the service and Users, full control for SYSTEM and
	# Administrators only. Nothing inherited, so a service can never replace its own binaries.
	static [string] InstallDirSddl([string]$component) {
		$sid = [Platform]::ServiceSid([Platform]::ServiceName($component))
		return "O:BAD:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)(A;OICI;0x1200a9;;;$sid)"
	}

	# The install-kind file: read for the service, nothing for Users.
	static [string] InstallKindSddl([string]$component) {
		$sid = [Platform]::ServiceSid([Platform]::ServiceName($component))
		return "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;$sid)"
	}

	# %ProgramData%\Gameweaver of the server, as `gw-server service install` sets it: the service
	# reads, nobody else has access and only SYSTEM and Administrators is inherited.
	static [string] DataRootSddl() {
		$sid = [Platform]::ServiceSid([Platform]::ServiceName("server"))
		return "O:BAD:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x1200a9;;;$sid)"
	}

	# A directory that has its permissions from the moment it exists.
	static [void] CreateDir([string]$path, [string]$sddl) {
		$acl = New-Object Security.AccessControl.DirectorySecurity
		$acl.SetSecurityDescriptorSddlForm($sddl)
		if ($global:PSVersionTable.PSEdition -eq "Core") {
			[void]([type]"System.IO.FileSystemAclExtensions")::CreateDirectory($acl, $path)
		} else {
			[void][IO.Directory]::CreateDirectory($path, $acl)
		}
	}

	# SIDs that may own what an install finds: SYSTEM, Administrators, TrustedInstaller, the
	# service and the administrator who runs this.
	static [string[]] TrustedOwners([string]$component) {
		return @("S-1-5-18", "S-1-5-32-544", [Platform]::ServiceSid("TrustedInstaller"),
			[Platform]::ServiceSid([Platform]::ServiceName($component)),
			[Security.Principal.WindowsIdentity]::GetCurrent().User.Value)
	}

	# Throws when path exists and is a link or belongs to somebody else: every user may create
	# files and folders below %ProgramData%.
	static [void] AssertTrusted([string]$path, [string[]]$owners) {
		$item = Get-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
		if ($null -eq $item) {
			return
		}
		if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
			throw "$path is a link; remove it and run this again"
		}
		$owner = (Get-Acl -LiteralPath $path).GetOwner([Security.Principal.SecurityIdentifier]).Value
		if ($owners -notcontains $owner) {
			throw ("$path already exists and is owned by $owner, not by SYSTEM or Administrators, so another user of this computer may have put it there. " +
				"If you know it, check what is in it and run: icacls `"$path`" /setowner *S-1-5-32-544  Otherwise move it away. Then run this again")
		}
	}

	static [void] SetAcl([string]$path, [string]$sddl) {
		$item = Get-Item -LiteralPath $path -Force
		$acl = if ($item.PSIsContainer) { New-Object Security.AccessControl.DirectorySecurity } else { New-Object Security.AccessControl.FileSecurity }
		$acl.SetSecurityDescriptorSddlForm($sddl)
		Set-Acl -LiteralPath $path -AclObject $acl
	}

	# A new directory only Administrators and SYSTEM can use; removed by the caller.
	static [string] PrivateDir([string]$prefix) {
		$path = Join-Path ([IO.Path]::GetTempPath()) ($prefix + "-" + [Guid]::NewGuid().ToString("N"))
		[void][IO.Directory]::CreateDirectory($path)
		[Platform]::SetAcl($path, "O:BAD:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")
		return $path
	}

	static [string] Sha256([string]$path) {
		return (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
	}

	static [string] Quote([string]$argument) {
		$escaped = [regex]::Replace($argument, '(\\*)"', '$1$1\"')
		$escaped = [regex]::Replace($escaped, '(\\+)$', '$1$1')
		return '"' + $escaped + '"'
	}

	# Starts a process whose standard input takes UTF-8 without a byte order mark. With code page
	# 65001, Windows PowerShell writes the mark first and it becomes part of a password or token.
	static [Diagnostics.Process] Start([Diagnostics.ProcessStartInfo]$info) {
		$previous = $null
		try {
			$current = [Console]::InputEncoding
			[Console]::InputEncoding = New-Object Text.UTF8Encoding($false)
			$previous = $current
		} catch {
			[Logger]::Debug("no console, so its input encoding stays as it is")
		}
		try {
			return [Diagnostics.Process]::Start($info)
		} finally {
			if ($null -ne $previous) {
				[Console]::InputEncoding = $previous
			}
		}
	}

	# Runs a program with an argument list (no shell). The optional text goes to its standard
	# input, never to its command line. Returns the exit code; output is passed to the console.
	static [int] Run([string]$file, [string[]]$arguments, [string]$stdin, [bool]$quiet) {
		$info = New-Object Diagnostics.ProcessStartInfo
		$info.FileName = $file
		$info.Arguments = (($arguments | ForEach-Object { [Platform]::Quote($_) }) -join " ")
		$info.UseShellExecute = $false
		$info.RedirectStandardOutput = $true
		$info.RedirectStandardError = $true
		$info.RedirectStandardInput = $true
		$info.CreateNoWindow = $true
		$process = [Platform]::Start($info)
		try {
			$errors = $process.StandardError.ReadToEndAsync()
			if ($stdin) {
				$process.StandardInput.Write($stdin)
			}
			$process.StandardInput.Close()
			$output = $process.StandardOutput.ReadToEnd()
			$process.WaitForExit()
			if (-not $quiet) {
				foreach ($text in @($output, $errors.Result)) {
					if ($text.Trim()) {
						Write-Host $text.TrimEnd()
					}
				}
			}
			return $process.ExitCode
		} finally {
			$process.Dispose()
		}
	}

	static [void] RunChecked([string]$file, [string[]]$arguments, [string]$what) {
		$code = [Platform]::Run($file, $arguments, "", $false)
		if ($code -ne 0) {
			throw "$what failed (exit code $code)"
		}
	}

	# The password rules of Windows can ask for three kinds of characters and refuse a part of the
	# account name, so a secret that misses them is drawn again.
	static [string] RandomSecret([int]$length) {
		$alphabet = "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789"
		$bytes = New-Object byte[] $length
		$rng = [Security.Cryptography.RandomNumberGenerator]::Create()
		try {
			do {
				$rng.GetBytes($bytes)
				$secret = -join @(foreach ($b in $bytes) { $alphabet[$b % $alphabet.Length] })
			} until ($secret -cmatch "[A-Z]" -and $secret -cmatch "[a-z]" -and $secret -match "[0-9]" -and $secret -notmatch "game|steam")
			return $secret
		} finally {
			$rng.Dispose()
		}
	}

	static [string] SemverOf([string]$text) {
		if ($text -match "([0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?)\s*$") {
			return $Matches[1]
		}
		throw "cannot read a version from '$text'"
	}
}

# The compiled helpers: HTTP with the certificate authority pin, zip extraction and LSA account
# rights. Compiled when the script starts so classes below can call them by name at run time.
class Native {
	static [bool] $Loaded = $false

	static [void] Load() {
		if ([Native]::Loaded) {
			return
		}
		$source = @'
using System;
using System.IO;
using System.IO.Compression;
using System.Net;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Net.Security;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Security.Authentication;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;

public static class GwHttp {
	public static string LastRetryAfter = "";
	const int MaxRedirects = 5;
	// How long a release host may stay silent, before the headers and between parts of a body.
	public static TimeSpan IdleTimeout = TimeSpan.FromSeconds(100);
	static bool certificateRefused = false;
	// What the certificate check of the newest pinned client decided.
	public static bool PinAccepted = false;
	public static bool PinRefused = false;

	// The client of release downloads: the system's certificate check, whose refusals it records
	// so that they are told apart from a connection that failed.
	public static HttpClient Plain() {
		HttpClientHandler handler = new HttpClientHandler();
		handler.AllowAutoRedirect = false;
		handler.SslProtocols = SslProtocols.Tls12 | (SslProtocols)12288;
		handler.ServerCertificateCustomValidationCallback = delegate (HttpRequestMessage message, X509Certificate2 leaf, X509Chain presented, SslPolicyErrors errors) {
			if (errors != SslPolicyErrors.None) {
				certificateRefused = true;
			}
			return errors == SslPolicyErrors.None;
		};
		HttpClient client = new HttpClient(handler);
		client.Timeout = IdleTimeout;
		return client;
	}

	// A client that accepts only a server whose chain holds a CA with the pinned public key
	// (SHA-256 of its SubjectPublicKeyInfo) and whose leaf matches the host name over TLS 1.3.
	// The callback belongs to this client; nothing process-wide changes.
	public static HttpClient Pinned(string caSha256) {
		HttpClientHandler handler = new HttpClientHandler();
		handler.AllowAutoRedirect = false;
		handler.SslProtocols = (SslProtocols)12288;
		PinAccepted = false;
		PinRefused = false;
		handler.ServerCertificateCustomValidationCallback = delegate (HttpRequestMessage message, X509Certificate2 leaf, X509Chain presented, SslPolicyErrors errors) {
			bool accepted = GwPin.Accept(caSha256, leaf, presented, errors);
			PinAccepted |= accepted;
			PinRefused |= !accepted;
			return accepted;
		};
		HttpClient client = new HttpClient(handler);
		client.Timeout = TimeSpan.FromMinutes(15);
		return client;
	}

	// Returns the HTTP status; a body larger than maxBytes is an error and a status other than
	// 200 leaves no file.
	public static int Download(HttpClient client, string url, string path, long maxBytes, string token) {
		using (HttpRequestMessage request = new HttpRequestMessage(HttpMethod.Get, url)) {
			if (!string.IsNullOrEmpty(token)) {
				request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", token);
			}
			using (HttpResponseMessage response = Send(client, request)) {
				return Save(response, path, maxBytes, System.Threading.Timeout.InfiniteTimeSpan);
			}
		}
	}

	// Download for release files, which hosts such as GitHub serve through a redirect. It takes
	// no token, and every address, the first and each redirect target, must be https. The client
	// must not follow redirects itself.
	public static int DownloadPublic(HttpClient client, string url, string path, long maxBytes) {
		Uri address = new Uri(url);
		for (int redirects = 0; ; redirects++) {
			if (address.Scheme != Uri.UriSchemeHttps) {
				throw new InvalidOperationException("the download address is not https");
			}
			using (HttpRequestMessage request = new HttpRequestMessage(HttpMethod.Get, address))
			using (HttpResponseMessage response = Send(client, request)) {
				int status = (int)response.StatusCode;
				Uri location = response.Headers.Location;
				bool redirect = status == 301 || status == 302 || status == 303 || status == 307 || status == 308;
				if (!redirect || location == null) {
					return Save(response, path, maxBytes, IdleTimeout);
				}
				if (redirects >= MaxRedirects) {
					throw new InvalidOperationException("the download was redirected more than " + MaxRedirects + " times");
				}
				address = location.IsAbsoluteUri ? location : new Uri(address, location);
			}
		}
	}

	// DownloadPublic for one release host: null on success, else why the host gave no usable
	// answer (no connection, a timeout, a broken transfer or an HTTP error). Everything that
	// refuses the answer, and every failure to write the file, is thrown.
	public static string TryDownloadPublic(HttpClient client, string url, string path, long maxBytes) {
		certificateRefused = false;
		string why;
		try {
			int status = DownloadPublic(client, url, path, maxBytes);
			if (status == 200) {
				return null;
			}
			why = "HTTP " + status;
		} catch (OperationCanceledException) {
			why = "timed out";
		} catch (HttpRequestException error) {
			if (certificateRefused) {
				throw new InvalidOperationException("the certificate of the host is not trusted");
			}
			why = Unreachable(error);
		} catch (GwBrokenTransfer error) {
			why = error.Message;
		}
		File.Delete(path);
		return why;
	}

	static string Unreachable(Exception error) {
		for (Exception cause = error; cause != null; cause = cause.InnerException) {
			SocketException socket = cause as SocketException;
			WebException web = cause as WebException;
			if (web != null && web.Status == WebExceptionStatus.TrustFailure) {
				throw new InvalidOperationException("the certificate of the host is not trusted");
			}
			if ((web != null && web.Status == WebExceptionStatus.NameResolutionFailure) || (socket != null && (socket.SocketErrorCode == SocketError.HostNotFound || socket.SocketErrorCode == SocketError.NoData || socket.SocketErrorCode == SocketError.TryAgain))) {
				return "the host name cannot be resolved";
			}
			if ((web != null && web.Status == WebExceptionStatus.Timeout) || (socket != null && socket.SocketErrorCode == SocketError.TimedOut)) {
				return "timed out";
			}
			if ((web != null && web.Status == WebExceptionStatus.ConnectFailure) || socket != null && (socket.SocketErrorCode == SocketError.ConnectionRefused || socket.SocketErrorCode == SocketError.NetworkUnreachable || socket.SocketErrorCode == SocketError.HostUnreachable)) {
				return "cannot connect";
			}
			if (cause is AuthenticationException || (web != null && web.Status == WebExceptionStatus.SecureChannelFailure)) {
				return "the TLS connection failed";
			}
		}
		return "the connection broke off";
	}

	static HttpResponseMessage Send(HttpClient client, HttpRequestMessage request) {
		return client.SendAsync(request, HttpCompletionOption.ResponseHeadersRead).GetAwaiter().GetResult();
	}

	static int Save(HttpResponseMessage response, string path, long maxBytes, TimeSpan idle) {
		int status = (int)response.StatusCode;
		LastRetryAfter = "";
		if (status != 200) {
			if (response.Headers.RetryAfter != null && response.Headers.RetryAfter.Delta.HasValue) {
				LastRetryAfter = ((int)response.Headers.RetryAfter.Delta.Value.TotalSeconds).ToString();
			}
			return status;
		}
		long? length = response.Content.Headers.ContentLength;
		if (length.HasValue && length.Value > maxBytes) {
			throw new InvalidOperationException("the download is larger than the expected " + maxBytes + " bytes");
		}
		using (Stream stream = response.Content.ReadAsStreamAsync().GetAwaiter().GetResult())
		using (FileStream file = new FileStream(path, FileMode.CreateNew, FileAccess.Write)) {
			byte[] buffer = new byte[81920];
			long total = 0;
			int read;
			while ((read = Read(stream, buffer, idle)) > 0) {
				total += read;
				if (total > maxBytes) {
					throw new InvalidOperationException("the download is larger than the expected " + maxBytes + " bytes");
				}
				file.Write(buffer, 0, read);
			}
			if (length.HasValue && total < length.Value) {
				throw new GwBrokenTransfer("the connection broke off");
			}
		}
		return 200;
	}

	// One part of a response body; only failures of the network side are a broken transfer.
	static int Read(Stream stream, byte[] buffer, TimeSpan idle) {
		try {
			System.Threading.Tasks.Task<int> part = stream.ReadAsync(buffer, 0, buffer.Length);
			if (!part.Wait(idle)) {
				throw new GwBrokenTransfer("timed out");
			}
			return part.Result;
		} catch (AggregateException) {
			throw new GwBrokenTransfer("the connection broke off");
		} catch (IOException) {
			throw new GwBrokenTransfer("the connection broke off");
		} catch (WebException) {
			throw new GwBrokenTransfer("the connection broke off");
		}
	}
}

public sealed class GwBrokenTransfer : Exception {
	public GwBrokenTransfer(string message) : base(message) {}
}

public static class GwPin {
	public static bool Accept(string pin, X509Certificate2 leaf, X509Chain presented, SslPolicyErrors errors) {
		if (leaf == null || (errors & SslPolicyErrors.RemoteCertificateNotAvailable) != 0 || (errors & SslPolicyErrors.RemoteCertificateNameMismatch) != 0) {
			return false;
		}
		X509Chain chain = new X509Chain();
		chain.ChainPolicy.RevocationMode = X509RevocationMode.NoCheck;
		chain.ChainPolicy.VerificationFlags = X509VerificationFlags.AllowUnknownCertificateAuthority;
		if (presented != null) {
			foreach (X509ChainElement element in presented.ChainElements) {
				chain.ChainPolicy.ExtraStore.Add(element.Certificate);
			}
		}
		chain.Build(leaf);
		foreach (X509ChainStatus status in chain.ChainStatus) {
			if (status.Status != X509ChainStatusFlags.UntrustedRoot && status.Status != X509ChainStatusFlags.NoError) {
				return false;
			}
		}
		for (int i = 1; i < chain.ChainElements.Count; i++) {
			X509Certificate2 candidate = chain.ChainElements[i].Certificate;
			if (IsCa(candidate) && string.Equals(SpkiSha256(candidate.RawData), pin, StringComparison.OrdinalIgnoreCase)) {
				return true;
			}
		}
		return false;
	}

	static bool IsCa(X509Certificate2 certificate) {
		foreach (X509Extension extension in certificate.Extensions) {
			X509BasicConstraintsExtension basic = extension as X509BasicConstraintsExtension;
			if (basic != null) {
				return basic.CertificateAuthority;
			}
		}
		return false;
	}

	// SHA-256 of the DER SubjectPublicKeyInfo inside a DER certificate.
	public static string SpkiSha256(byte[] certificate) {
		int[] outer = Tlv(certificate, 0);
		int[] tbs = Tlv(certificate, outer[1]);
		int offset = tbs[1];
		if (certificate[offset] == 0xA0) {
			offset = Tlv(certificate, offset)[2];
		}
		// serial, signature algorithm, issuer, validity, subject
		for (int i = 0; i < 5; i++) {
			offset = Tlv(certificate, offset)[2];
		}
		int end = Tlv(certificate, offset)[2];
		byte[] spki = new byte[end - offset];
		Array.Copy(certificate, offset, spki, 0, spki.Length);
		using (SHA256 sha = SHA256.Create()) {
			return BitConverter.ToString(sha.ComputeHash(spki)).Replace("-", "").ToLowerInvariant();
		}
	}

	// { tag offset, content offset, end offset } of the DER element at offset.
	static int[] Tlv(byte[] data, int offset) {
		int position = offset + 1;
		int length = data[position++];
		if ((length & 0x80) != 0) {
			int count = length & 0x7F;
			length = 0;
			for (int i = 0; i < count; i++) {
				length = (length << 8) | data[position++];
			}
		}
		return new int[] { offset, position, position + length };
	}
}

public static class GwZip {
	// Extracts every entry below root and refuses one that would land outside it.
	public static void Extract(string zip, string root) {
		string full = Path.GetFullPath(root).TrimEnd('\\') + "\\";
		using (ZipArchive archive = ZipFile.OpenRead(zip)) {
			foreach (ZipArchiveEntry entry in archive.Entries) {
				string target = Path.GetFullPath(Path.Combine(root, entry.FullName));
				if (!target.StartsWith(full, StringComparison.OrdinalIgnoreCase)) {
					throw new InvalidOperationException("the zip holds an entry outside its folder: " + entry.FullName);
				}
				if (entry.FullName.EndsWith("/")) {
					Directory.CreateDirectory(target);
					continue;
				}
				Directory.CreateDirectory(Path.GetDirectoryName(target));
				entry.ExtractToFile(target, false);
			}
		}
	}
}

public static class GwLsa {
	[StructLayout(LayoutKind.Sequential)]
	struct LSA_OBJECT_ATTRIBUTES {
		public int Length;
		public IntPtr RootDirectory;
		public IntPtr ObjectName;
		public int Attributes;
		public IntPtr SecurityDescriptor;
		public IntPtr SecurityQualityOfService;
	}

	[StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
	struct LSA_UNICODE_STRING {
		public ushort Length;
		public ushort MaximumLength;
		public string Buffer;
	}

	[DllImport("advapi32.dll")]
	static extern uint LsaOpenPolicy(IntPtr system, ref LSA_OBJECT_ATTRIBUTES attributes, int access, out IntPtr handle);

	[DllImport("advapi32.dll")]
	static extern uint LsaAddAccountRights(IntPtr policy, byte[] sid, LSA_UNICODE_STRING[] rights, int count);

	[DllImport("advapi32.dll")]
	static extern uint LsaClose(IntPtr handle);

	[DllImport("advapi32.dll")]
	static extern int LsaNtStatusToWinError(uint status);

	public static void Grant(string sidText, string right) {
		System.Security.Principal.SecurityIdentifier sid = new System.Security.Principal.SecurityIdentifier(sidText);
		byte[] bytes = new byte[sid.BinaryLength];
		sid.GetBinaryForm(bytes, 0);
		LSA_OBJECT_ATTRIBUTES attributes = new LSA_OBJECT_ATTRIBUTES();
		attributes.Length = Marshal.SizeOf(typeof(LSA_OBJECT_ATTRIBUTES));
		IntPtr policy;
		// POLICY_CREATE_ACCOUNT | POLICY_LOOKUP_NAMES
		uint status = LsaOpenPolicy(IntPtr.Zero, ref attributes, 0x810, out policy);
		if (status != 0) {
			throw new InvalidOperationException("cannot open the local security policy (error " + LsaNtStatusToWinError(status) + ")");
		}
		try {
			LSA_UNICODE_STRING name = new LSA_UNICODE_STRING();
			name.Buffer = right;
			name.Length = (ushort)(right.Length * 2);
			name.MaximumLength = (ushort)(name.Length + 2);
			status = LsaAddAccountRights(policy, bytes, new LSA_UNICODE_STRING[] { name }, 1);
			if (status != 0) {
				throw new InvalidOperationException("cannot grant " + right + " (error " + LsaNtStatusToWinError(status) + ")");
			}
		} finally {
			LsaClose(policy);
		}
	}
}
'@
		# PowerShell 7 references the whole framework by default, and naming assemblies replaces that
		# set; Windows PowerShell needs these named.
		$references = @{}
		if ($global:PSVersionTable.PSEdition -ne "Core") {
			$references["ReferencedAssemblies"] = "System.Net.Http", "System.Security", "System.IO.Compression", "System.IO.Compression.FileSystem"
		}
		Add-Type -TypeDefinition $source @references
		[Native]::Loaded = $true
	}

	static [object] Lookup([string]$name) {
		[Native]::Load()
		return ($name -as [type])
	}

	static [object] PlainClient() {
		$type = [Native]::Lookup("GwHttp")
		return $type::Plain()
	}

	static [object] PinnedClient([string]$pin) {
		$type = [Native]::Lookup("GwHttp")
		return $type::Pinned($pin.ToLowerInvariant())
	}

	static [bool] PinAccepted() {
		$type = [Native]::Lookup("GwHttp")
		return $type::PinAccepted
	}

	static [bool] PinRefused() {
		$type = [Native]::Lookup("GwHttp")
		return $type::PinRefused
	}

	static [int] Download([object]$client, [string]$url, [string]$path, [int64]$maxBytes, [string]$token) {
		$type = [Native]::Lookup("GwHttp")
		return $type::Download($client, $url, $path, $maxBytes, $token)
	}

	static [int] DownloadPublic([object]$client, [string]$url, [string]$path, [int64]$maxBytes) {
		$type = [Native]::Lookup("GwHttp")
		return $type::DownloadPublic($client, $url, $path, $maxBytes)
	}

	static [string] TryDownloadPublic([object]$client, [string]$url, [string]$path, [int64]$maxBytes) {
		$type = [Native]::Lookup("GwHttp")
		return $type::TryDownloadPublic($client, $url, $path, $maxBytes)
	}

	static [string] RetryAfter() {
		$type = [Native]::Lookup("GwHttp")
		return $type::LastRetryAfter
	}

	static [void] Extract([string]$zip, [string]$root) {
		$type = [Native]::Lookup("GwZip")
		$type::Extract($zip, $root)
	}

	static [void] Grant([string]$sid, [string]$right) {
		$type = [Native]::Lookup("GwLsa")
		$type::Grant($sid, $right)
	}

	static [string] SpkiSha256([byte[]]$certificate) {
		$type = [Native]::Lookup("GwPin")
		return $type::SpkiSha256($certificate)
	}
}

# Fetches the files a Gameweaver server offers to a host installing Woven, sending the token
# only on the pinned client.
class ServerSession {
	[object] $Client
	[string] $Base
	[string] $Token

	ServerSession([string]$server, [string]$pin, [string]$token) {
		$this.Client = [Native]::PinnedClient($pin)
		$this.Base = "$server/woven/v1/install/files"
		$this.Token = $token
	}

	[void] Fetch([string]$name, [string]$path, [int64]$limit) {
		$status = [Native]::Download($this.Client, "$($this.Base)/$name", $path, $limit, $this.Token)
		if ($status -eq 401) {
			throw "the token is invalid, used, expired or over its download limit"
		}
		if ($status -eq 429 -or $status -eq 503) {
			throw "the server is busy; retry in $([Native]::RetryAfter()) seconds"
		}
		if ($status -ne 200) {
			throw "the server answered HTTP $status for $name"
		}
	}
}

# A signature checker: the release's gw-verify.exe, or minisign 2.0 or newer.
class Checker {
	[string] $Kind
	[string] $Path

	Checker([string]$kind, [string]$path) {
		$this.Kind = $kind
		$this.Path = $path
	}

	# True only when the signature on file is by a release key.
	[bool] Verify([string]$file, [string]$signature) {
		if ($this.Kind -eq "gw-verify") {
			return ([Platform]::Run($this.Path, @("verify", $file, $signature), "", $true) -eq 0)
		}
		foreach ($key in @([Stamp]::KeyCurrent, [Stamp]::KeyNext)) {
			if (-not [Stamp]::IsSet($key)) {
				continue
			}
			if ([Platform]::Run($this.Path, @("-V", "-m", $file, "-x", $signature, "-P", $key), "", $true) -eq 0) {
				return $true
			}
		}
		return $false
	}

	static [bool] MinisignIsRecent([string]$path) {
		try {
			$text = & $path -v 2>&1 | Out-String
			if ($text -match "([0-9]+)\.([0-9]+)") {
				return [int]$Matches[1] -ge 2
			}
		} catch {
			return $false
		}
		return $false
	}
}

# The files of a release, from the stamped download address or its fallback. A host that gives
# no usable answer is reported by the caller; a refused answer is thrown here.
class ReleaseHost {
	static [string] Name([string]$base) {
		return ($base -replace "^https://", "" -replace "/.*$", "")
	}

	# "" on success, else "<file>: <why>" for a host that gave no usable answer.
	static [string] Fetch([object]$client, [string]$base, [string]$version, [string]$name, [string]$path, [int64]$limit) {
		$why = ""
		try {
			$why = [Native]::TryDownloadPublic($client, [Stamp]::Url($base, $version, $name), $path, $limit)
		} catch {
			throw "refusing $name from $([ReleaseHost]::Name($base)): $($_.Exception.GetBaseException().Message); nothing was installed"
		}
		if ($why) {
			return "${name}: $why"
		}
		return ""
	}
}

# Finds a checker whose hash matches the stamped value. A candidate is copied into the private
# directory, hashed there and run from there, so what was hashed is what runs.
class CheckerResolver {
	[string] $Target
	[string] $Work
	[string] $ScriptDir
	[string] $Explicit
	[string] $MinisignPath
	[object] $Session

	CheckerResolver([string]$work, [string]$scriptDir, [string]$explicit, [string]$minisign) {
		$this.Target = [Platform]::Target()
		$this.Work = $work
		$this.ScriptDir = $scriptDir
		$this.Explicit = $explicit
		$this.MinisignPath = $minisign
		$this.Session = $null
	}

	[object] Pinned() {
		return [Stamp]::Checker($this.Target)
	}

	[object] TryCopy([string]$source) {
		$pin = $this.Pinned()
		if ($null -eq $pin -or -not $source -or -not (Test-Path -LiteralPath $source -PathType Leaf)) {
			return $null
		}
		if ((Get-Item -LiteralPath $source).Length -ne $pin.Size) {
			return $null
		}
		$copy = Join-Path $this.Work ("gw-verify-" + [Guid]::NewGuid().ToString("N") + ".exe")
		Copy-Item -LiteralPath $source -Destination $copy
		if ([Platform]::Sha256($copy) -ne $pin.Sha256) {
			Remove-Item -LiteralPath $copy -Force
			return $null
		}
		return [Checker]::new("gw-verify", $copy)
	}

	# A checker given with -Verifier or lying next to the script, or $null.
	[object] Local() {
		if ($this.Explicit) {
			$found = $this.TryCopy($this.Explicit)
			if ($null -eq $found) {
				throw "-Verifier does not match the checker stamped into this script (version $([Stamp]::Version))"
			}
			return $found
		}
		return $this.TryCopy((Join-Path $this.ScriptDir "gw-verify.exe"))
	}

	# The script's own release publishes its checker; it is used only after the hash check.
	# Why holds the reason when the host gave no usable answer.
	[object] FromRelease([object]$client, [string]$base) {
		$result = [pscustomobject]@{ Checker = $null; Why = "" }
		if (-not $this.Pinned()) {
			return $result
		}
		$name = "gameweaver-verify-$([Stamp]::Version)-$($this.Target).exe"
		$download = Join-Path $this.Work ("release-verify-" + [Guid]::NewGuid().ToString("N") + ".exe")
		$result.Why = [ReleaseHost]::Fetch($client, $base, [Stamp]::Version, $name, $download, $this.Pinned().Size)
		if (-not $result.Why) {
			$result.Checker = $this.TryCopy($download)
			if ($null -eq $result.Checker) {
				throw "refusing $name from $([ReleaseHost]::Name($base)): it does not match the checker stamped into this script; nothing was installed"
			}
		}
		return $result
	}

	# minisign 2.0 or newer, or $null.
	[object] FromMinisign() {
		$minisign = $this.MinisignPath
		if (-not $minisign) {
			$command = Get-Command minisign.exe -ErrorAction SilentlyContinue
			if ($command) {
				$minisign = $command.Source
			}
		}
		if ($minisign -and [Checker]::MinisignIsRecent($minisign) -and [Stamp]::IsSet([Stamp]::KeyCurrent)) {
			return [Checker]::new("minisign", $minisign)
		}
		return $null
	}

	[string] NoCheckerMessage() {
		return ("no signature checker matches this script (version $([Stamp]::Version)). Fixes: download install.ps1 from the " +
			"server's Add host dialog (it always matches that server), pass -Verifier with the gw-verify.exe of this release, " +
			"or install minisign 2.0 or newer.")
	}

	[object] Resolve([bool]$allowRegistry) {
		$found = $this.Local()
		if ($found) {
			return $found
		}
		if ($this.Session -and $this.Pinned()) {
			$fetched = Join-Path $this.Work "server-verify.exe"
			try {
				$this.Session.Fetch("verifier-$($this.Target)", $fetched, $this.Pinned().Size)
				$found = $this.TryCopy($fetched)
				if ($found) {
					return $found
				}
				[Logger]::Warn("the server's checker is from another release than this script ($([Stamp]::Version))")
			} catch {
				[Logger]::Debug("the server's checker is not available: $($_.Exception.Message)")
			}
		}
		if ($allowRegistry -and [Stamp]::IsSet([Stamp]::Registry) -and $this.Pinned()) {
			$client = [Native]::PlainClient()
			$bases = @([Stamp]::Bases())
			for ($i = 0; $i -lt $bases.Count; $i++) {
				$got = $this.FromRelease($client, $bases[$i])
				if ($got.Checker) {
					return $got.Checker
				}
				$next = ""
				if ($i + 1 -lt $bases.Count) {
					$next = "; using $([ReleaseHost]::Name($bases[$i + 1])) instead"
				}
				[Logger]::Warn("no usable answer from $([ReleaseHost]::Name($bases[$i])) ($($got.Why))$next")
			}
		}
		$found = $this.FromMinisign()
		if ($found) {
			return $found
		}
		throw $this.NoCheckerMessage()
	}
}

class Manifest {
	# Verifies the signature on manifest, then parses it; the scope must be woven-bundle.
	static [object] LoadVerified([object]$checker, [string]$manifestPath, [string]$signaturePath) {
		if (-not $checker.Verify($manifestPath, $signaturePath)) {
			throw "the signature of $(Split-Path -Leaf $manifestPath) is not valid"
		}
		$manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
		if ($manifest.scope -ne "woven-bundle") {
			throw "the manifest scope is '$($manifest.scope)', not woven-bundle"
		}
		return $manifest
	}

	static [object] Entry([object]$manifest, [string]$key) {
		$property = $manifest.artifacts.PSObject.Properties[$key]
		if ($null -eq $property) {
			throw "the bundle lists no $key"
		}
		$entry = $property.Value
		if ($entry.url -notmatch "^[A-Za-z0-9._+-]+$" -or $entry.sha256 -notmatch "^[0-9a-f]{64}$" -or [int64]$entry.size -le 0) {
			throw "the bundle entry for $key is malformed"
		}
		return $entry
	}

	# The file must match the listed size and SHA-256.
	static [void] CheckFile([object]$entry, [string]$path) {
		if ((Get-Item -LiteralPath $path).Length -ne [int64]$entry.size -or [Platform]::Sha256($path) -ne $entry.sha256) {
			throw "$(Split-Path -Leaf $path) does not match the size and SHA-256 listed in the signed manifest"
		}
	}
}

class Accounts {
	static [string] $Game = "gameweaver-game"
	static [string] $Steam = "gameweaver-steam"

	# New-LocalUser of PowerShell 7 fails on a type that only Windows PowerShell has, so the
	# account cmdlets run there.
	static [void] LoadCmdlets() {
		if ($global:PSVersionTable.PSEdition -eq "Core") {
			Import-Module Microsoft.PowerShell.LocalAccounts -UseWindowsPowerShell -Global -Force -WarningAction SilentlyContinue
		}
	}

	# Creates the local account, or resets its password when it exists. The password is only
	# returned; it is never printed or written down by this script.
	static [string] Ensure([string]$name, [string]$description) {
		$password = [Platform]::RandomSecret(40)
		$secure = ConvertTo-SecureString $password -AsPlainText -Force
		if (Get-LocalUser -Name $name -ErrorAction SilentlyContinue) {
			Set-LocalUser -Name $name -Password $secure
		} else {
			New-LocalUser -Name $name -Password $secure -Description $description -PasswordNeverExpires -UserMayNotChangePassword -AccountNeverExpires | Out-Null
		}
		return $password
	}

	static [void] Remove([string]$name) {
		if (Get-LocalUser -Name $name -ErrorAction SilentlyContinue) {
			Remove-LocalUser -Name $name
		}
	}
}

class Deployer {
	[string] $Component
	[string] $InstallDir
	[string] $ServiceName
	[string] $Exe
	[string] $Work

	Deployer([string]$component, [string]$work) {
		$this.Component = $component
		$this.InstallDir = [Platform]::InstallDir($component)
		$this.ServiceName = [Platform]::ServiceName($component)
		$this.Exe = Join-Path $this.InstallDir "gw-$component.exe"
		$this.Work = $work
	}

	[bool] Exists() {
		return [bool](Get-Service -Name $this.ServiceName -ErrorAction SilentlyContinue)
	}

	[void] EnsureInstallDir() {
		if (-not (Test-Path -LiteralPath $this.InstallDir)) {
			[void][IO.Directory]::CreateDirectory($this.InstallDir)
		}
		[Platform]::SetAcl($this.InstallDir, [Platform]::InstallDirSddl($this.Component))
	}

	[void] StopService() {
		$service = Get-Service -Name $this.ServiceName -ErrorAction SilentlyContinue
		if ($service -and $service.Status -ne "Stopped") {
			[Logger]::Info("Stopping $($this.ServiceName)")
			[Platform]::RunChecked($this.Exe, @("service", "stop"), "stopping $($this.ServiceName)")
		}
	}

	# The setup's registry key of this component, or $null. Administrators only can write it.
	[object] SetupKey([bool]$writable) {
		$view = [Microsoft.Win32.RegistryView]::Registry64
		$machine = [Microsoft.Win32.RegistryKey]::OpenBaseKey([Microsoft.Win32.RegistryHive]::LocalMachine, $view)
		try {
			return $machine.OpenSubKey("Software\Gameweaver\$(Split-Path -Leaf $this.InstallDir)", $writable)
		} finally {
			$machine.Dispose()
		}
	}

	# Whether the setup program manages this component: its key names a folder that still holds the
	# kind it wrote. A key can outlive the install it describes.
	static [bool] IsSetupInstall([string]$dir) {
		return [bool]$dir -and (Test-Path -LiteralPath (Join-Path $dir "install-kind") -PathType Leaf)
	}

	# Names the package kind for the service and the update helper; without it neither updates this
	# install. An install the setup program completed keeps the setup's kind. The service may read
	# the file, not change it.
	[void] WriteInstallKind() {
		$key = $this.SetupKey($false)
		if ($null -ne $key) {
			try {
				if ([Deployer]::IsSetupInstall([string]$key.GetValue("InstallDir"))) {
					return
				}
			} finally {
				$key.Dispose()
			}
			# An install the setup program began is continued as a zip install.
			$key = $this.SetupKey($true)
			try {
				$key.DeleteValue("Unfinished", $false)
			} finally {
				$key.Dispose()
			}
		}
		$path = Join-Path $this.InstallDir "install-kind"
		[IO.File]::WriteAllText($path, "zip`n")
		[Platform]::SetAcl($path, [Platform]::InstallKindSddl($this.Component))
	}

	# Files below the zip root that go next to the executable; the helper has its own folder.
	[void] CopyRelease([string]$stage) {
		$names = @("gw-$($this.Component).exe", "LICENSE", "THIRD_PARTY_LICENSES.md", "README.txt", "$($this.Component).example.toml")
		if ($this.Component -eq "woven") {
			$names += "gw-shim.exe"
		}
		foreach ($name in $names) {
			$source = Join-Path $stage $name
			if (Test-Path -LiteralPath $source -PathType Leaf) {
				Copy-Item -LiteralPath $source -Destination (Join-Path $this.InstallDir $name) -Force
			} elseif ($name -like "gw-*") {
				throw "the zip does not hold $name"
			}
		}
	}

	# Adds UpdateHelper\bin\<version>\gw-update-helper.exe. Another build of the same version, or a
	# file that was copied only in part, is replaced unless the helper is running.
	[string] InstallHelper([string]$stage, [string]$version) {
		$source = Join-Path $stage "gw-update-helper.exe"
		if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
			throw "the zip does not hold gw-update-helper.exe"
		}
		$dir = Join-Path $this.InstallDir "UpdateHelper\bin\$version"
		$target = Join-Path $dir "gw-update-helper.exe"
		if (Test-Path -LiteralPath $target) {
			if ([Platform]::Sha256($target) -eq [Platform]::Sha256($source)) {
				return $target
			}
			$service = Get-Service -Name "GameweaverUpdate$(Split-Path -Leaf $this.InstallDir)" -ErrorAction SilentlyContinue
			if ($service -and $service.Status -ne "Stopped") {
				throw "the update helper is running; run this again when the update has finished"
			}
		}
		[void][IO.Directory]::CreateDirectory($dir)
		Copy-Item -LiteralPath $source -Destination $target -Force
		return $target
	}

	# The server's bundle: staged beside the live directory and swapped by rename.
	[void] ReplaceBundle([string]$stage) {
		$source = Join-Path $stage "woven-bundle"
		if (-not (Test-Path -LiteralPath $source -PathType Container)) {
			throw "the server zip does not hold woven-bundle"
		}
		$live = Join-Path $this.InstallDir "woven-bundle"
		$id = [Guid]::NewGuid().ToString("N")
		$incoming = "$live.new-$id"
		$aside = "$live.old-$id"
		Copy-Item -LiteralPath $source -Destination $incoming -Recurse
		if (Test-Path -LiteralPath $live) {
			Move-Item -LiteralPath $live -Destination $aside
		}
		Move-Item -LiteralPath $incoming -Destination $live
		if (Test-Path -LiteralPath $aside) {
			Remove-Item -LiteralPath $aside -Recurse -Force
		}
	}

	[void] RegisterHelper([string]$helper) {
		[Platform]::RunChecked($helper, @("service", "install", "--component", $this.Component), "registering the update helper service")
	}
}

#endregion Classes

#region Script Execution

# What a failure from here on leaves behind, for the message after the error; empty while nothing
# was changed.
$script:FailureHint = ""

function Get-FailureHint {
	param([bool]$Upgrade)
	$title = [Platform]::ServiceName($Component)
	$programs = [Platform]::InstallDir($Component)
	$data = [Platform]::ProgramData()
	if ($Upgrade) {
		return "The upgrade did not finish: files in $programs may be from two versions and the service $title may be stopped. " +
			"Configuration and data were kept. Fix the cause and run the same command again."
	}
	$accounts = if ($Component -eq "woven") { ", the accounts $([Accounts]::Game) and $([Accounts]::Steam)" } else { "" }
	$token = if ($Server -or $Enroll) { " The host was not enrolled; if the token has expired by then, create a new command in Add host." } else { "" }
	return "The install did not finish. It may have left program files in $programs, folders below $data$accounts and the service $title. " +
		"Nothing has to be removed: fix the cause and run the same command again.$token"
}

function Confirm-Action {
	param([string]$Question)
	if ($Yes) {
		return $true
	}
	$answer = Read-Host "$Question [y/N]"
	return $answer -match "^(y|yes)$"
}

function Read-ZipVersion {
	param([string]$Stage, [string]$Name)
	$exe = Join-Path $Stage $Name
	$text = & $exe version 2>&1 | Out-String
	return [Platform]::SemverOf($text.Trim())
}

function Get-ListenPort {
	param([string]$Section = "woven", [int]$Default = 7443)
	$config = Join-Path ([Platform]::ProgramData()) "server.toml"
	$port = $Default
	if (Test-Path -LiteralPath $config) {
		$current = ""
		foreach ($line in Get-Content -LiteralPath $config) {
			if ($line -match "^\s*\[([^\]]+)\]") {
				$current = $Matches[1]
			} elseif ($current -eq $Section -and $line -match '^\s*bind\s*=\s*["''][^"'']*:([0-9]{1,5})["'']') {
				$port = [int]$Matches[1]
			}
		}
	}
	return $port
}

# The first server.toml, in a folder other users cannot write to. An existing file is kept.
function Write-ServerConfig {
	$data = [Platform]::ProgramData()
	$owners = [Platform]::TrustedOwners("server")
	if (-not (Test-Path -LiteralPath $data)) {
		[Platform]::CreateDir($data, [Platform]::DataRootSddl())
	}
	[Platform]::AssertTrusted($data, $owners)
	[Platform]::SetAcl($data, [Platform]::DataRootSddl())
	$config = Join-Path $data "server.toml"
	[Platform]::AssertTrusted($config, $owners)
	if (-not (Test-Path -LiteralPath $config)) {
		$logs = Join-Path $data "logs"
		[IO.File]::WriteAllText($config, "[log]`r`ndir = '$logs'`r`n", (New-Object Text.UTF8Encoding($false)))
	}
}

function Install-Server {
	param([object]$Deployer, [string]$Stage, [string]$Version)
	$upgrade = $Deployer.Exists()
	if (-not $upgrade) {
		# Before anything is changed, and before the port is read from the file.
		$owners = [Platform]::TrustedOwners("server")
		foreach ($path in @([Platform]::ProgramData(), (Join-Path ([Platform]::ProgramData()) "server.toml"))) {
			[Platform]::AssertTrusted($path, $owners)
		}
	}
	[Logger]::Info($(if ($upgrade) { "Upgrading the server to $Version" } else { "Installing the server $Version" }))
	$script:FailureHint = Get-FailureHint -Upgrade $upgrade
	$Deployer.EnsureInstallDir()
	$Deployer.WriteInstallKind()
	$helper = $Deployer.InstallHelper($Stage, $Version)
	if ($upgrade) {
		$Deployer.StopService()
	}
	$Deployer.CopyRelease($Stage)
	$Deployer.ReplaceBundle($Stage)
	$data = [Platform]::ProgramData()
	if (-not $upgrade) {
		# Before the service exists: a run after a later failure is an upgrade and does not ask.
		$port = Get-ListenPort
		$open = $OpenFirewall -or (-not $Yes -and (Confirm-Action "Allow Woven hosts to reach this server on TCP $port through Windows Firewall?"))
		if ($open) {
			$netsh = "$env:SystemRoot\System32\netsh.exe"
			[void][Platform]::Run($netsh, @("advfirewall", "firewall", "delete", "rule", "name=Gameweaver Woven listener"), "", $true)
			[Platform]::RunChecked($netsh, @("advfirewall", "firewall", "add", "rule", "name=Gameweaver Woven listener", "dir=in", "action=allow", "protocol=TCP", "localport=$port", "program=$($Deployer.Exe)"), "adding the firewall rule")
		}
		# After the question, so that nothing waits for an answer between the folder and the
		# service, which checks the owner of both files again.
		Write-ServerConfig
		[Platform]::RunChecked($Deployer.Exe, @("service", "install", "--helper", $helper), "registering the service")
	} else {
		$Deployer.RegisterHelper($helper)
	}
	[Platform]::RunChecked($Deployer.Exe, @("service", "start"), "starting the service")
	[Logger]::Success("The server $Version is running as NT SERVICE\$($Deployer.ServiceName)")
	if (-not $upgrade) {
		[Logger]::Info("Open http://127.0.0.1:$(Get-ListenPort -Section "http" -Default 7080) on this machine; the first-run setup token is in $data\data\setup-token")
	}
}

function Install-Woven {
	param([object]$Deployer, [string]$Stage, [string]$Version)
	$upgrade = $Deployer.Exists()
	[Logger]::Info($(if ($upgrade) { "Upgrading Woven to $Version (running game servers keep running)" } else { "Installing Woven $Version" }))
	$script:FailureHint = Get-FailureHint -Upgrade $upgrade
	$gamePassword = ""
	$steamPassword = ""
	if (-not $upgrade) {
		[Native]::Load()
		[Accounts]::LoadCmdlets()
		$gamePassword = [Accounts]::Ensure([Accounts]::Game, "Gameweaver game servers")
		$steamPassword = [Accounts]::Ensure([Accounts]::Steam, "Gameweaver SteamCMD")
		foreach ($account in @([Accounts]::Game, [Accounts]::Steam)) {
			$sid = (New-Object Security.Principal.NTAccount $account).Translate([Security.Principal.SecurityIdentifier]).Value
			[Native]::Grant($sid, "SeBatchLogonRight")
		}
		$serviceSid = [Platform]::ServiceSid($Deployer.ServiceName)
		foreach ($right in @("SeAssignPrimaryTokenPrivilege", "SeIncreaseQuotaPrivilege")) {
			[Native]::Grant($serviceSid, $right)
		}
	}
	$Deployer.EnsureInstallDir()
	$Deployer.WriteInstallKind()
	$helper = $Deployer.InstallHelper($Stage, $Version)
	if ($upgrade) {
		$Deployer.StopService()
	}
	$Deployer.CopyRelease($Stage)
	if (-not $upgrade) {
		# The service comes last: its existence tells a later run that the accounts are ready.
		$code = [Platform]::Run($Deployer.Exe, @("service", "prepare"), "$gamePassword`n$steamPassword`n", $false)
		$gamePassword = ""
		$steamPassword = ""
		if ($code -ne 0) {
			throw "preparing the game account directories failed (exit code $code)"
		}
		[Platform]::RunChecked($Deployer.Exe, @("service", "install"), "registering the service")
	} elseif ([Platform]::Run($Deployer.Exe, @("service", "prepare-updates"), "", $false) -ne 0) {
		# Only updates need this folder, so its failure does not leave Woven stopped.
		[Logger]::Warn("the folder for updates could not be prepared, so updates from the web page will fail; fix the cause above and run this again")
	}
	$Deployer.RegisterHelper($helper)
	[Platform]::RunChecked($Deployer.Exe, @("service", "start"), "starting the service")
	[Logger]::Success("Woven $Version is running as NT SERVICE\$($Deployer.ServiceName)")
}

# Downloads and checks every file of a release from one host into Dir, so that no file of another
# host is used. Returns "" on success, else why the host gave no usable answer; with HasNext
# (another host remains) that includes a missing checker when there is no minisign either.
function Get-ReleaseFromHost {
	param([object]$Resolver, [object]$Client, [string]$Base, [string]$Release, [string]$Name, [string]$Dir, [bool]$HasNext)
	[void][IO.Directory]::CreateDirectory($Dir)
	$zip = Join-Path $Dir $Name
	$sums = Join-Path $Dir "SHA256SUMS"
	$signature = Join-Path $Dir "SHA256SUMS.minisig2"
	[Logger]::Info("Downloading the signed checksums of release $Release from $([ReleaseHost]::Name($Base))")
	foreach ($item in @(@("SHA256SUMS", $sums, 1MB), @("SHA256SUMS.minisig2", $signature, 16KB))) {
		$why = [ReleaseHost]::Fetch($Client, $Base, $Release, $item[0], $item[1], [int64]$item[2])
		if ($why) {
			return $why
		}
	}
	$checker = $Resolver.Local()
	if (-not $checker) {
		$got = $Resolver.FromRelease($Client, $Base)
		$checker = $got.Checker
		if (-not $checker) {
			$checker = $Resolver.FromMinisign()
		}
		if (-not $checker) {
			if ($got.Why -and $HasNext) {
				return $got.Why
			}
			throw $Resolver.NoCheckerMessage()
		}
	}
	if (-not $checker.Verify($sums, $signature)) {
		throw "the signature of SHA256SUMS is not valid; nothing was installed"
	}
	$line = Get-Content -LiteralPath $sums | Where-Object { $_ -match "^([0-9a-f]{64}) [ *](.+)$" -and $Matches[2] -eq $Name } | Select-Object -First 1
	if (-not $line) {
		throw "SHA256SUMS does not list $Name"
	}
	$expected = ($line -split " ")[0]
	[Logger]::Info("Downloading $Name")
	$why = [ReleaseHost]::Fetch($Client, $Base, $Release, $Name, $zip, 2GB)
	if ($why) {
		return $why
	}
	if ([Platform]::Sha256($zip) -ne $expected) {
		throw "the SHA-256 of $Name does not match SHA256SUMS; nothing was installed"
	}
	return ""
}

# The verified release zip, from the stamped download address or, when that gives no usable
# answer, from the fallback.
function Get-ReleaseZip {
	param([object]$Resolver, [object]$Client, [string]$Work, [string]$Release, [string]$Name)
	$bases = @([Stamp]::Bases())
	$failures = @()
	for ($i = 0; $i -lt $bases.Count; $i++) {
		$dir = Join-Path $Work "release-$i"
		$hasNext = $i + 1 -lt $bases.Count
		$why = Get-ReleaseFromHost -Resolver $Resolver -Client $Client -Base $bases[$i] -Release $Release -Name $Name -Dir $dir -HasNext $hasNext
		if (-not $why) {
			[Logger]::Success("Signature and SHA-256 verified")
			return Join-Path $dir $Name
		}
		$failures += "$([ReleaseHost]::Name($bases[$i])) ($why)"
		if ($hasNext) {
			[Logger]::Warn("no usable answer from $($failures[-1]); using $([ReleaseHost]::Name($bases[$i + 1])) instead and downloading every release file again from there")
		}
	}
	throw ("cannot download the release from $($failures -join ' or from '); nothing was installed. A develop snapshot or an unknown " +
		"version has no published release files. Download the release files yourself and install with -ZipPath")
}

function Resolve-ReleaseZip {
	param([object]$Resolver, [string]$Work, [string]$Target)
	if ($ZipPath) {
		if (-not (Test-Path -LiteralPath $ZipPath -PathType Leaf)) {
			throw "-ZipPath does not exist: $ZipPath"
		}
		$copy = Join-Path $Work "release.zip"
		Copy-Item -LiteralPath $ZipPath -Destination $copy
		if ($BundleManifest) {
			Confirm-OfflineFile -Resolver $Resolver -Work $Work -Path $copy -Key "woven-zip-$Target"
		} else {
			[Logger]::Warn("no signature was checked for $ZipPath; it is installed as given")
		}
		return $copy
	}
	if (-not [Stamp]::IsSet([Stamp]::Registry) -or -not [Stamp]::IsSet([Stamp]::Version)) {
		throw "this copy of install.ps1 is not stamped for a release; use -ZipPath, or the script from a release"
	}
	$release = if ($Version) { $Version } else { [Stamp]::Version }
	$name = "gameweaver-$Component-$release-$Target.zip"
	return Get-ReleaseZip -Resolver $Resolver -Client ([Native]::PlainClient()) -Work $Work -Release $release -Name $name
}

function Confirm-OfflineFile {
	param([object]$Resolver, [string]$Work, [string]$Path, [string]$Key)
	$checker = $Resolver.Resolve($false)
	$manifestCopy = Join-Path $Work "woven-bundle.json"
	$signatureCopy = Join-Path $Work "woven-bundle.json.minisig2"
	Copy-Item -LiteralPath $BundleManifest -Destination $manifestCopy
	$signatureSource = "$BundleManifest.minisig2"
	if (-not (Test-Path -LiteralPath $signatureSource)) {
		throw "the signature $signatureSource is missing"
	}
	Copy-Item -LiteralPath $signatureSource -Destination $signatureCopy
	$manifest = [Manifest]::LoadVerified($checker, $manifestCopy, $signatureCopy)
	[Manifest]::CheckFile([Manifest]::Entry($manifest, $Key), $Path)
	[Logger]::Success("The manifest signature, size and SHA-256 match")
}

function Assert-ServerArguments {
	param([string]$Url = $Server, [string]$Parameter = "-Server")
	if ($Url -notmatch "^https://([A-Za-z0-9.-]+|\[[0-9A-Fa-f:]+\]):([0-9]{1,5})$" -or [int]$Matches[2] -lt 1 -or [int]$Matches[2] -gt 65535) {
		throw "$Parameter must look like https://host:port, with no credentials, path or query"
	}
	if ($CaSha256 -notmatch "^[0-9A-Fa-f]{64}$") {
		throw "-CaSha256 must be 64 hexadecimal characters"
	}
}

function Read-EnrollToken {
	$text = $env:GW_ENROLL_TOKEN
	if ($text) {
		Remove-Item Env:\GW_ENROLL_TOKEN
	} else {
		try {
			$secure = Read-Host "Enrollment token" -AsSecureString
		} catch {
			throw "no terminal for the token prompt; set GW_ENROLL_TOKEN"
		}
		$pointer = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($secure)
		try {
			$text = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($pointer)
		} finally {
			[Runtime.InteropServices.Marshal]::ZeroFreeBSTR($pointer)
		}
	}
	if ($text -notmatch "^[0-9A-Fa-f]{64}$") {
		throw "the enrollment token is not 64 hexadecimal characters"
	}
	return $text
}

# Fails unless the server presents the pinned certificate authority. No token is sent; only the
# TLS handshake counts, not the answer.
function Confirm-ServerPin {
	param([string]$Url, [string]$Work)
	if (-not [Platform]::HasTls13([Environment]::OSVersion.Version)) {
		[Logger]::Warn("this Windows has no TLS 1.3, so $Url is not checked before the download; Woven checks -CaSha256 itself before it sends the token")
		return
	}
	[Logger]::Info("Checking the certificate authority of $Url against the pin")
	$client = [Native]::PinnedClient($CaSha256)
	$client.Timeout = [TimeSpan]::FromSeconds(30)
	try {
		[void][Native]::Download($client, "$Url/", (Join-Path $Work "pin-check"), 1MB, "")
	} catch {
		if ([Native]::PinRefused()) {
			throw "the server did not present a certificate authority matching -CaSha256, or its certificate is for another name; the token was not sent"
		}
		if (-not [Native]::PinAccepted()) {
			throw "cannot read a certificate chain from $($Url -replace "^https://", ''); the token was not sent"
		}
	} finally {
		$client.Dispose()
	}
}

# Installs Woven from a Gameweaver server: pin, verify, download, install, enroll.
function Install-WovenFromServer {
	param([object]$Resolver, [string]$Work, [string]$Target)
	Assert-ServerArguments
	$token = Read-EnrollToken
	$session = [ServerSession]::new($Server, $CaSha256, $token)
	$Resolver.Session = $session
	$manifestPath = Join-Path $Work "woven-bundle.json"
	$signaturePath = Join-Path $Work "woven-bundle.json.minisig2"
	[Logger]::Info("Checking the server certificate authority and downloading the signed manifest")
	$session.Fetch("woven-bundle.json", $manifestPath, 1MB)
	$session.Fetch("woven-bundle.json.minisig2", $signaturePath, 64KB)
	$checker = $Resolver.Resolve($true)
	$manifest = [Manifest]::LoadVerified($checker, $manifestPath, $signaturePath)
	[Logger]::Info("Server $Server offers Woven $($manifest.version)")
	if ([Stamp]::IsSet([Stamp]::Version) -and $manifest.version -ne [Stamp]::Version) {
		[Logger]::Warn("this script is from release $([Stamp]::Version) but the server's bundle is $($manifest.version)")
	}
	if (-not (Confirm-Action "Install Woven $($manifest.version) from this server?")) {
		throw "canceled"
	}
	$key = "woven-$Kind-$Target"
	$entry = [Manifest]::Entry($manifest, $key)
	$file = Join-Path $Work $entry.url
	[Logger]::Info("Downloading $key")
	$session.Fetch($key, $file, [int64]$entry.size)
	[Manifest]::CheckFile($entry, $file)
	Unblock-File -LiteralPath $file
	[Logger]::Success("Size and SHA-256 match the signed manifest")
	return [pscustomobject]@{ File = $file; Token = $token; Manifest = $manifestPath; Signature = $signaturePath }
}

# The setup's command line: silent, plus the verified listing for its rollback seed. The listing
# is passed only when both files exist, and a path with a quote is refused.
function Get-NsisArguments {
	param([string]$Manifest, [string]$Signature)
	$arguments = "/S"
	if ($Manifest.Contains('"') -or $Signature.Contains('"')) {
		throw "the verified manifest path contains a quote"
	}
	if ($Manifest -and $Signature -and (Test-Path -LiteralPath $Manifest) -and (Test-Path -LiteralPath $Signature)) {
		$arguments += " /SEEDMANIFEST=`"$Manifest`" /SEEDSIG=`"$Signature`""
	}
	return $arguments
}

function Install-NsisSetup {
	param([string]$Path, [string]$Manifest = "", [string]$Signature = "")
	[Logger]::Info("Running the Woven setup")
	$arguments = Get-NsisArguments -Manifest $Manifest -Signature $Signature
	$process = Start-Process -FilePath $Path -ArgumentList $arguments -Wait -PassThru
	if ($process.ExitCode -ne 0) {
		# 5 and 7 are failures of a step; the other codes are refusals before any change.
		if ($process.ExitCode -in @(5, 7)) {
			$script:FailureHint = Get-FailureHint -Upgrade $false
		}
		throw "the Woven setup failed (exit code $($process.ExitCode))"
	}
}

function Invoke-Enroll {
	param([string]$Token, [string]$Url)
	$exe = Join-Path ([Platform]::InstallDir("woven")) "gw-woven.exe"
	[Logger]::Info("Enrolling this host")
	$code = [Platform]::Run($exe, @("enroll", "--server", $Url, "--ca-sha256", $CaSha256.ToLowerInvariant(), "--token-file", "-"), $Token, $false)
	if ($code -ne 0) {
		throw ("Woven is installed but not enrolled (exit code $code). Retry only the enrollment with: & `"$exe`" enroll " +
			"--server $Url --ca-sha256 $($CaSha256.ToLowerInvariant()) (it asks for the token; create a new one if this one was used or expired)")
	}
}

function Invoke-Main {
	$start = Get-Date
	if (-not [Platform]::IsElevated()) {
		throw "run this script from an elevated PowerShell (Run as administrator)"
	}
	if ($Uninstall) {
		$script = Join-Path $PSScriptRoot "uninstall.ps1"
		if (-not (Test-Path -LiteralPath $script)) {
			throw "uninstall.ps1 was not found next to install.ps1"
		}
		& $script -Component $Component -Purge:$Purge -Force:$Force
		return
	}
	if ($Server -and $Component -ne "woven") {
		throw "-Server applies to -Component woven only"
	}
	if ($Server) {
		Assert-ServerArguments
	}
	if ($Enroll) {
		if ($Server) {
			throw "-Enroll and -Server cannot be used together"
		}
		if ($NoEnroll) {
			throw "-Enroll and -NoEnroll cannot be used together"
		}
		if ($Component -ne "woven") {
			throw "-Enroll is for the woven component"
		}
		if (-not $CaSha256) {
			throw "-Enroll needs -CaSha256"
		}
		Assert-ServerArguments -Url $Enroll -Parameter "-Enroll"
	}
	if ($RegistryBase) {
		if ($RegistryBase -notmatch "^https://") {
			throw "the registry address must start with https://"
		}
		if ($RegistryBase -notmatch "^https://[A-Za-z0-9.:/_~-]+$") {
			throw "the registry address has unexpected characters or credentials"
		}
		[Stamp]::Registry = $RegistryBase
		[Stamp]::Fallback = ""
	}
	$target = [Platform]::Target()
	$work = [Platform]::PrivateDir("gw-install")
	$token = ""
	try {
		$resolver = [CheckerResolver]::new($work, $PSScriptRoot, $Verifier, $Minisign)
		if ($Verifier) {
			[void]$resolver.Resolve($false)
		}
		if ($Minisign -and -not [Checker]::MinisignIsRecent($Minisign)) {
			throw "-Minisign must be minisign 2.0 or newer"
		}
		$zip = ""
		$setup = ""
		$seedManifest = ""
		$seedSignature = ""
		if ($Enroll) {
			$token = Read-EnrollToken
			Confirm-ServerPin -Url $Enroll -Work $work
		}
		if ($Server) {
			if ($InstallerPath -or $ZipPath) {
				throw "-Server downloads the installer; use -ZipPath or -InstallerPath with -BundleManifest for an offline install"
			}
			$got = Install-WovenFromServer -Resolver $resolver -Work $work -Target $target
			$token = $got.Token
			if ($Kind -eq "zip") { $zip = $got.File } else { $setup = $got.File }
			$seedManifest = $got.Manifest
			$seedSignature = $got.Signature
		} elseif ($InstallerPath) {
			if (-not $BundleManifest) {
				[Logger]::Warn("no signature was checked for $InstallerPath; it is installed as given")
			}
			$setup = Join-Path $work "setup.exe"
			Copy-Item -LiteralPath $InstallerPath -Destination $setup
			if ($BundleManifest) {
				Confirm-OfflineFile -Resolver $resolver -Work $work -Path $setup -Key "woven-nsis-$target"
				$seedManifest = Join-Path $work "woven-bundle.json"
				$seedSignature = Join-Path $work "woven-bundle.json.minisig2"
			}
			Unblock-File -LiteralPath $setup
		} else {
			$zip = Resolve-ReleaseZip -Resolver $resolver -Work $work -Target $target
			Unblock-File -LiteralPath $zip
		}
		if ($setup) {
			Install-NsisSetup -Path $setup -Manifest $seedManifest -Signature $seedSignature
		} else {
			$stage = Join-Path $work "stage"
			[Native]::Extract($zip, $stage)
			$deployer = [Deployer]::new($Component, $work)
			$version = Read-ZipVersion -Stage $stage -Name "gw-$Component.exe"
			if ($Component -eq "server") {
				Install-Server -Deployer $deployer -Stage $stage -Version $version
			} else {
				Install-Woven -Deployer $deployer -Stage $stage -Version $version
			}
		}
		$script:FailureHint = ""
		if ($Component -eq "woven") {
			if (($Server -or $Enroll) -and -not $NoEnroll) {
				Invoke-Enroll -Token $token -Url $(if ($Enroll) { $Enroll } else { $Server })
			} else {
				$exe = Join-Path ([Platform]::InstallDir("woven")) "gw-woven.exe"
				[Logger]::Info("Next step, with the command the server shows when you add a host:")
				[Logger]::Info("& `"$exe`" enroll --server <server> --ca-sha256 <fingerprint>")
			}
		}
		[Logger]::Debug("Finished in $([int]((Get-Date) - $start).TotalSeconds) s")
	} finally {
		$token = ""
		if (Test-Path -LiteralPath $work) {
			Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
		}
	}
}

# Dot-sourcing loads the classes and functions only, for tests.
if ($MyInvocation.InvocationName -ne ".") {
	try {
		Invoke-Main
	} catch {
		Write-Host "FAILURE: $($_.Exception.Message)" -ForegroundColor Red
		if ($script:FailureHint) {
			Write-Host $script:FailureHint -ForegroundColor Yellow
		}
		exit 1
	}
}

#endregion Script Execution
