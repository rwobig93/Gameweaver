<#
.SYNOPSIS
Windows steps of the Gameweaver NSIS installers that NSIS cannot do itself.

.DESCRIPTION
Installed by the setup executables to <install dir>\Setup and run by them and by the uninstaller
with an absolute Windows PowerShell path, an action name and fixed arguments. The two actions for
the install folder run from the private temporary folder of the setup, because nothing may run from
the install folder before it is checked. The script never reads configuration from the environment
and prints one result line per action.

Actions:
  CheckInstallDir   Refuses an install folder that the setup must not fill (see -State).
  SecureInstallDir  Checks it again, creates it when it is missing and sets its permissions.
  PrepareWoven      First Woven install: creates the game and SteamCMD accounts with random
                    passwords, grants their logon right and the service SID its privileges, passes
                    the passwords to "gw-woven service prepare" on standard input and runs
                    "service install" last, so a registered service is always prepared.
  WriteServerConfig Writes the first server.toml unless one exists.
  ListenPort        Prints the Woven listener port from server.toml (7443 by default).
  WebPort           Prints the web page port from server.toml (7080 by default).
  ListGames         Prints "<pid> <path>" for each game server supervisor of Woven.
  StopGames         Stops those supervisors and their child processes.
  RemoveAccounts    Removes the game and SteamCMD accounts.

Exit: 0 done; 1 the action failed; 6 the install folder was refused, nothing was changed.

.PARAMETER Action
The action to run.

.PARAMETER Exe
PrepareWoven: the installed gw-woven.exe.

.PARAMETER ServiceSid
PrepareWoven: the SID of the component service (S-1-5-80-...).

.PARAMETER Path
CheckInstallDir, SecureInstallDir: the install folder.

.PARAMETER State
CheckInstallDir, SecureInstallDir: New for a folder the user chose, which must be empty or missing;
Unfinished for the default folder and for one a setup began to fill; Installed for the folder of an
existing install.

.PARAMETER Sddl
SecureInstallDir: the security descriptor of the install folder.

.EXAMPLE
powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File gw-setup.ps1 -Action ListGames

.NOTES
Author: Gameweaver contributors
Source: packaging/windows/nsis/gw-setup.ps1
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $true)]
	[ValidateSet("CheckInstallDir", "SecureInstallDir", "PrepareWoven", "WriteServerConfig", "ListenPort", "WebPort", "ListGames", "StopGames", "RemoveAccounts")]
	[string]$Action,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Exe,

	[Parameter(Mandatory = $false)]
	[ValidatePattern("^S-1-5-80(-[0-9]+){5}$")]
	[string]$ServiceSid,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Path,

	[Parameter(Mandatory = $false)]
	[ValidateSet("New", "Unfinished", "Installed")]
	[string]$State = "New",

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Sddl
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = "Stop"

#region Classes

class Logger {
	static [void] Info([string]$message) {
		Write-Host $message
	}
}

# A folder or file the setup must not use; the message says what to do instead.
class Refusal : Exception {
	Refusal([string]$message) : base($message) {
	}
}

class Layout {
	static [string] $Game = "gameweaver-game"
	static [string] $Steam = "gameweaver-steam"

	static [string] DataRoot() {
		return Join-Path $env:ProgramData "Gameweaver"
	}

	# DataRoot of the server, as `gw-server service install` sets it: the service reads, nobody else
	# has access and only SYSTEM and Administrators is inherited.
	static [string] DataRootSddl() {
		return "O:BAD:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x1200a9;;;$([Folder]::ServiceSid("GameweaverServer")))"
	}
}

# Checks and permissions of folders other users may have been able to write to.
class Folder {
	# S-1-5-80-<SHA-1 of the upper-cased UTF-16LE name as five little-endian uint32>.
	static [string] ServiceSid([string]$name) {
		$digest = [Security.Cryptography.SHA1]::Create().ComputeHash([Text.Encoding]::Unicode.GetBytes($name.ToUpperInvariant()))
		return "S-1-5-80-" + ((0..4 | ForEach-Object { [BitConverter]::ToUInt32($digest, 4 * $_) }) -join "-")
	}

	# SIDs that may own what the setup finds: SYSTEM, Administrators, TrustedInstaller, the server
	# service and the administrator who runs the setup.
	static [string[]] TrustedOwners() {
		return @("S-1-5-18", "S-1-5-32-544", [Folder]::ServiceSid("TrustedInstaller"), [Folder]::ServiceSid("GameweaverServer"),
			[Security.Principal.WindowsIdentity]::GetCurrent().User.Value)
	}

	# The file or folder itself, never what a link leads to, or $null.
	static [object] Item([string]$path) {
		$item = Get-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
		# Windows PowerShell fails on a method that returns the empty answer itself.
		if ($null -eq $item) {
			return $null
		}
		return $item
	}

	static [void] RequireNoLink([string]$path) {
		$item = [Folder]::Item($path)
		if ($null -ne $item -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
			throw [Refusal]::new("$path is a link, which another user could point elsewhere. Use the folder it leads to, or remove it.")
		}
	}

	static [void] RequireOwner([string]$path, [string[]]$owners) {
		if ($null -eq [Folder]::Item($path)) {
			return
		}
		$owner = (Get-Acl -LiteralPath $path).GetOwner([Security.Principal.SecurityIdentifier]).Value
		if ($owners -notcontains $owner) {
			throw [Refusal]::new("$path is owned by $owner, not by SYSTEM or Administrators, so another user of this computer may have put it there. " +
				"If you know it, check what is in it and run: icacls `"$path`" /setowner *S-1-5-32-544  Otherwise choose another folder or move it away.")
		}
	}

	static [bool] IsEmpty([string]$path) {
		return @([IO.Directory]::EnumerateFileSystemEntries($path) | Select-Object -First 1).Count -eq 0
	}

	# The uninstaller and the permissions of the setup belong to a folder of its own.
	static [void] RequireEmpty([string]$path) {
		if ($null -ne [Folder]::Item($path) -and -not [Folder]::IsEmpty($path)) {
			throw [Refusal]::new("$path is not empty. Choose an empty or a new folder for Gameweaver.")
		}
	}

	# The path written out in full: no "..", no short name, no network or device path and no drive
	# root, so that what is checked is what is used.
	static [void] RequirePlainPath([string]$path) {
		if ($path -notmatch "^[A-Za-z]:\\[^\\]" -or [IO.Path]::GetFullPath($path).TrimEnd("\") -ne $path.TrimEnd("\")) {
			throw [Refusal]::new("$path cannot be used. Give the full path of a folder on a drive of this computer, without short names or '..'.")
		}
	}

	# Refuses an install folder the setup must not fill. The folder of an existing install was
	# locked when it was made, so only its owner is checked.
	static [void] Check([string]$path, [string]$state, [string[]]$owners) {
		if ($state -eq "New") {
			[Folder]::RequirePlainPath($path)
			$at = $path.TrimEnd("\")
			while ($at -and $at.Length -gt 3) {
				[Folder]::RequireNoLink($at)
				[Folder]::RequireOwner($at, $owners)
				$at = Split-Path -Parent $at
			}
			$item = [Folder]::Item($path)
			if ($null -ne $item -and -not $item.PSIsContainer) {
				throw [Refusal]::new("$path is a file. Choose a folder.")
			}
			[Folder]::RequireEmpty($path)
			return
		}
		if ($state -eq "Unfinished") {
			[Folder]::RequireNoLink($path)
		}
		[Folder]::RequireOwner($path, $owners)
	}

	# A folder that has its permissions from the moment it exists; so have the folders above it that
	# are created with it.
	static [void] Create([string]$path, [string]$sddl) {
		$acl = New-Object Security.AccessControl.DirectorySecurity
		$acl.SetSecurityDescriptorSddlForm($sddl)
		[void][IO.Directory]::CreateDirectory($path, $acl)
	}

	static [void] SetAcl([string]$path, [string]$sddl) {
		$sections = [Security.AccessControl.AccessControlSections]::Access
		if ($sddl.StartsWith("O:")) {
			$sections = $sections -bor [Security.AccessControl.AccessControlSections]::Owner
		}
		$acl = New-Object Security.AccessControl.DirectorySecurity
		$acl.SetSecurityDescriptorSddlForm($sddl, $sections)
		[IO.Directory]::SetAccessControl($path, $acl)
	}

	static [void] Secure([string]$path, [string]$state, [string]$sddl, [string[]]$owners) {
		[Folder]::Check($path, $state, $owners)
		if ($null -eq [Folder]::Item($path)) {
			if ($state -ne "New") {
				# %ProgramFiles%\Gameweaver is shared by both components and keeps inherited permissions.
				[void][IO.Directory]::CreateDirectory((Split-Path -Parent $path))
			}
			[Folder]::Create($path, $sddl)
		}
		[Folder]::RequireOwner($path, $owners)
		[Folder]::SetAcl($path, $sddl)
		if ($state -eq "New") {
			# Until now somebody else could have put a file there.
			[Folder]::RequireEmpty($path)
		}
	}
}

class Native {
	static [bool] $Loaded = $false

	# LSA account rights, the one call here that has no cmdlet.
	static [void] Load() {
		if ([Native]::Loaded) {
			return
		}
		$source = @'
using System;
using System.Runtime.InteropServices;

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
		Add-Type -TypeDefinition $source
		[Native]::Loaded = $true
	}

	static [void] Grant([string]$sid, [string]$right) {
		[Native]::Load()
		([type]"GwLsa")::Grant($sid, $right)
	}
}

class Runner {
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
			[Logger]::Info("no console, so its input encoding stays as it is")
		}
		try {
			return [Diagnostics.Process]::Start($info)
		} finally {
			if ($null -ne $previous) {
				[Console]::InputEncoding = $previous
			}
		}
	}

	# Runs a program without a shell. The optional text goes to its standard input, never to its
	# command line. Output is passed to the console; returns the exit code.
	static [int] Run([string]$file, [string[]]$arguments, [string]$stdin) {
		$info = New-Object Diagnostics.ProcessStartInfo
		$info.FileName = $file
		$info.Arguments = (($arguments | ForEach-Object { [Runner]::Quote($_) }) -join " ")
		$info.UseShellExecute = $false
		$info.RedirectStandardOutput = $true
		$info.RedirectStandardError = $true
		$info.RedirectStandardInput = $true
		$info.CreateNoWindow = $true
		$process = [Runner]::Start($info)
		try {
			$errors = $process.StandardError.ReadToEndAsync()
			if ($stdin) {
				$process.StandardInput.Write($stdin)
			}
			$process.StandardInput.Close()
			$output = $process.StandardOutput.ReadToEnd()
			$process.WaitForExit()
			foreach ($text in @($output, $errors.Result)) {
				if ($text.Trim()) {
					Write-Host $text.TrimEnd()
				}
			}
			return $process.ExitCode
		} finally {
			$process.Dispose()
		}
	}

	static [void] RunChecked([string]$file, [string[]]$arguments, [string]$what) {
		$code = [Runner]::Run($file, $arguments, "")
		if ($code -ne 0) {
			throw "$what failed (exit code $code)"
		}
	}
}

class Accounts {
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

	# Creates the local account, or resets its password when it exists. The password is only
	# returned; it is never printed or written down.
	static [string] Ensure([string]$name, [string]$description) {
		$password = [Accounts]::RandomSecret(40)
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

class Setup {
	static [void] PrepareWoven([string]$exe, [string]$serviceSid) {
		$gamePassword = [Accounts]::Ensure([Layout]::Game, "Gameweaver game servers")
		$steamPassword = [Accounts]::Ensure([Layout]::Steam, "Gameweaver SteamCMD")
		foreach ($account in @([Layout]::Game, [Layout]::Steam)) {
			$sid = (New-Object Security.Principal.NTAccount $account).Translate([Security.Principal.SecurityIdentifier]).Value
			[Native]::Grant($sid, "SeBatchLogonRight")
		}
		foreach ($right in @("SeAssignPrimaryTokenPrivilege", "SeIncreaseQuotaPrivilege")) {
			[Native]::Grant($serviceSid, $right)
		}
		$code = [Runner]::Run($exe, @("service", "prepare"), "$gamePassword`n$steamPassword`n")
		$gamePassword = ""
		$steamPassword = ""
		if ($code -ne 0) {
			throw "preparing the game account directories failed (exit code $code)"
		}
		[Runner]::RunChecked($exe, @("service", "install"), "registering the service")
	}

	static [void] WriteServerConfig() {
		$data = [Layout]::DataRoot()
		$owners = [Folder]::TrustedOwners()
		$sddl = [Layout]::DataRootSddl()
		[Folder]::RequireNoLink($data)
		if (-not (Test-Path -LiteralPath $data)) {
			[Folder]::Create($data, $sddl)
		}
		[Folder]::RequireOwner($data, $owners)
		[Folder]::SetAcl($data, $sddl)
		$config = Join-Path $data "server.toml"
		[Folder]::RequireNoLink($config)
		[Folder]::RequireOwner($config, $owners)
		if (Test-Path -LiteralPath $config) {
			[Logger]::Info("keeping $config")
			return
		}
		$logs = Join-Path $data "logs"
		$text = "[log]`r`ndir = '$logs'`r`n"
		[IO.File]::WriteAllText($config, $text, (New-Object Text.UTF8Encoding($false)))
		[Logger]::Info("wrote $config")
	}

	static [int] ListenPort([string]$Table, [int]$Default) {
		$config = Join-Path ([Layout]::DataRoot()) "server.toml"
		$port = $Default
		if (Test-Path -LiteralPath $config) {
			$section = ""
			foreach ($line in Get-Content -LiteralPath $config) {
				if ($line -match "^\s*\[([^\]]+)\]") {
					$section = $Matches[1]
				} elseif ($section -eq $Table -and $line -match '^\s*bind\s*=\s*["''][^"'']*:([0-9]{1,5})["'']') {
					$port = [int]$Matches[1]
				}
			}
		}
		return $port
	}

	# Game server supervisors (gw-shim.exe copies below the Woven state).
	static [object[]] Games() {
		$root = (Join-Path ([Layout]::DataRoot()) "Woven\").ToLowerInvariant()
		return @(Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -and $_.ExecutablePath.ToLowerInvariant().StartsWith($root) })
	}

	static [void] ListGames() {
		foreach ($game in [Setup]::Games()) {
			Write-Host "$($game.ProcessId) $($game.ExecutablePath)"
		}
	}

	static [void] StopGames() {
		foreach ($game in [Setup]::Games()) {
			& "$env:SystemRoot\System32\taskkill.exe" /PID $game.ProcessId /T /F | Out-Null
		}
	}

	static [void] RemoveAccounts() {
		foreach ($account in @([Layout]::Game, [Layout]::Steam)) {
			[Accounts]::Remove($account)
		}
	}
}

#endregion Classes

#region Script Execution

try {
	switch ($Action) {
		"CheckInstallDir" {
			if (-not $Path) {
				throw "CheckInstallDir needs -Path"
			}
			[Folder]::Check($Path, $State, [Folder]::TrustedOwners())
		}
		"SecureInstallDir" {
			if (-not $Path -or -not $Sddl) {
				throw "SecureInstallDir needs -Path and -Sddl"
			}
			[Folder]::Secure($Path, $State, $Sddl, [Folder]::TrustedOwners())
		}
		"PrepareWoven" {
			if (-not $Exe -or -not $ServiceSid) {
				throw "PrepareWoven needs -Exe and -ServiceSid"
			}
			[Setup]::PrepareWoven($Exe, $ServiceSid)
		}
		"WriteServerConfig" { [Setup]::WriteServerConfig() }
		"ListenPort" { Write-Host ([Setup]::ListenPort("woven", 7443)) }
		"WebPort" { Write-Host ([Setup]::ListenPort("http", 7080)) }
		"ListGames" { [Setup]::ListGames() }
		"StopGames" { [Setup]::StopGames() }
		"RemoveAccounts" { [Setup]::RemoveAccounts() }
	}
} catch {
	if ($_.Exception -is [Refusal] -and $Action -in @("CheckInstallDir", "SecureInstallDir")) {
		Write-Host $_.Exception.Message
		exit 6
	}
	Write-Host "FAILURE: $($_.Exception.Message)"
	exit 1
}

#endregion Script Execution
