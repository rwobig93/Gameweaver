# Windows packaging

Audience: contributors and maintainers.

The Windows zip install is `packaging/windows/install.ps1` and `uninstall.ps1` plus the `gw-server service` and `gw-woven service` commands. This page describes the layout they create, how the scripts verify what they install and how to test them. The guided installer (NSIS, [below](#nsis-installers)) shares the layout.

## Files

| Path | Role |
| --- | --- |
| `packaging/windows/install.ps1` | Install, upgrade, server mode for Woven (`-Server`) and release install with enrollment (`-Enroll`); also forwards `-Uninstall` to `uninstall.ps1` |
| `packaging/windows/uninstall.ps1` | Stops game servers (Woven), removes services and program files, `-Purge` for data |
| `packaging/windows/nsis/` | NSIS installer sources: `woven.nsi`, `server.nsi`, shared `common.nsh`, and `gw-setup.ps1` (accounts, config and game server steps NSIS cannot do) |
| `scripts/ci/package-nsis.sh` | Builds `gameweaver-<component>-<version>-<arch>-setup.exe` with `makensis` |
| `scripts/ci/package-zip.ps1` | Builds `gameweaver-<component>-<version>-<target>.zip` and stamps `install.ps1`; the zip carries `THIRD_PARTY_LICENSES.md` ([release-builds.md](release-builds.md#third-party-licenses)) |
| `scripts/ci/test-windows-packaging.ps1` (`just test-windows-packaging`) | Unelevated tests of the script helpers, the pinned client and the packaging |
| `scripts/ci/test-windows-install.ps1` | Real installs on a throwaway machine, run by hand ([below](#install-test-on-a-throwaway-machine)) |
| `crates/gw-server/src/service/windows.rs` | SCM entry point and `gw-server service install\|uninstall\|start\|stop\|status` |
| `crates/gw-woven/src/service/windows.rs` | The same for Woven, plus `service prepare` and `service prepare-updates` |

## Layout

| What | Path | Access |
| --- | --- | --- |
| Program files | `%ProgramFiles%\Gameweaver\<Server\|Woven>` | SYSTEM and Administrators full; Users and the service SID read and execute, inherited, nothing else |
| Install kind | `<install>\install-kind` containing `zip` or `nsis`, written by `install.ps1` on every install and upgrade, or by the setup. `install.ps1` leaves it alone when a setup manages the install, which is when the registered folder still holds the file. `uninstall.ps1` removes the setup's registry keys with the component, unless they name another folder. `gw-server service install` writes `zip` when it is missing. Without the file the component cannot update itself | owner Administrators; SYSTEM and Administrators full, the service read |
| Update helper | `<install>\UpdateHelper\bin\<version>\gw-update-helper.exe`; the helper service points at the newest | inherited from the install dir; the helper deletes other version dirs when it starts |
| Server bundle | `<install>\woven-bundle\`, replaced as a whole by rename | inherited from the install dir |
| Shared data root | `%ProgramData%\Gameweaver` | SYSTEM and Administrators full, protected. The server adds read and execute for its service. Woven locks it only while other accounts can change it, and then adds read and execute for Users, because game servers look up every folder on their path |
| Server config and key | `%ProgramData%\Gameweaver\server.toml`, `%ProgramData%\Gameweaver\kek` | SYSTEM and Administrators full, the service read |
| Server data and logs | `%ProgramData%\Gameweaver\data`, `...\logs` (or the paths in `server.toml`) | SYSTEM and Administrators full, the service modify, protected |
| Update spool | `%ProgramData%\Gameweaver\<Server\|Woven>\updates`, created by `service install` and for Woven by `service prepare` too. An upgrade of Woven runs `service prepare-updates`, because installs by 0.4.0 and older have no spool; it secures only the shared root and the spool, and a failure is a warning | SYSTEM and Administrators full, the service modify; the parent gives the service read and execute only, so the service cannot create the spool itself |
| Woven data | `%ProgramData%\Gameweaver\Woven` | see [woven-service.md](woven-service.md#windows-service-account-and-data-directory) |

Every directory `service install` creates gets a protected DACL and Administrators as owner.

Any user can create files and folders in `%ProgramData%`, so nothing found there is used before its owner is known. A directory must be owned by SYSTEM, Administrators or `TrustedInstaller`. `server.toml`, `woven.toml` and `kek` may also belong to the user who runs the install (a moved file keeps its owner, and a policy can make the user the owner of new files), and `server.toml` and `kek` to the server's service. Links are refused, and for the server's files hard links too. The message names the path and the `icacls /setowner` command. `gw-server service install` secures the shared root and checks `server.toml` before it loads it; `install.ps1` and `gw-setup.ps1` check the same before they change anything and create the root with its final DACL, `install.ps1` after the firewall question.

 The spool is deliberately outside `paths.data_dir`: the helper opens it by path chain without following reparse points ([ADR 0004](adr/0004-privileged-update-helper.md#spool-rules)), so the server's own data directory, which it may reorganize, must not be on that chain. The KEK is generated in an elevated shell, so `service install` re-applies its DACL to add read for the service SID; the default owner-and-administrators DACL would lock the service out.

The install dir ACL is the whole protection of the binaries: the service accounts never get write access, so a compromised service cannot replace itself. `install.ps1` sets it with SDDL before the first file is copied and every file inherits it.

## Service registration

`gw-server service install` and `gw-woven service install` register `GameweaverServer` and `GameweaverWoven`: own process, delayed automatic start, virtual account `NT SERVICE\<name>`, restart after 10, 30 and 60 s (also for service-specific exit codes), unrestricted service SID. The server runs `gw-server run --windows-service`; `service::HostHooks` carries the stop request and the ready signal from the SCM thread into the run loop, so the stop cancels the same shutdown token as Ctrl+C. `service install` opens the new service with the right to start it, because Windows refuses recovery actions that restart a service on a handle without it. The helper services are registered by `gw-update-helper service install --component <c>` from the newest `UpdateHelper\bin\<version>`; an upgrade runs the same command from the new version dir, which repoints the service.

Woven also needs the game and SteamCMD accounts. `install.ps1` creates the local users with random passwords (`Set-LocalUser` resets them on a fresh install), grants `SeBatchLogonRight` to the accounts and `SeAssignPrimaryTokenPrivilege` and `SeIncreaseQuotaPrivilege` to the Woven service SID through `LsaAddAccountRights` (ADR 0003), then pipes both passwords to `gw-woven service prepare` on standard input. `prepare` calls `prepare_layout` and `prepare_steam_layout` and stores the passwords with `GameCredential::store`. Passwords never reach a command line, a file or the console. PowerShell 7 cannot create local users with its own module, so `install.ps1` loads the one of Windows PowerShell there.

### Running an install again

A first install that fails at any step can be run again. `gw-woven service install` runs after `service prepare`, and the server does all its preparation inside `service install`, so **a registered service always means a prepared one**. Both installers decide by that:

- No service: the whole first install runs again. Accounts get new passwords, files are replaced, existing configuration, key and data are kept
- Service registered, a later step failed (helper registration, start): the run is an upgrade, which repeats the steps that are left

Keep this order when you add a step: everything a game server needs goes before the registration. The step that fails prints what it may have left behind. An `UpdateHelper\bin\<version>` helper that differs from the one in the package is replaced unless the helper service runs.

## Verification

`install.ps1` is stamped by `package-zip.ps1` on single lines ending in `# stamp:<name>`: the version, the registry location and package name, the two release public keys and the SHA-256 and size of the `gw-verify.exe` of both Windows targets. The x64 and arm64 zips therefore carry byte-identical scripts, and an unstamped script (the repository copy) refuses to download.

The checker is chosen in this order: `-Verifier`, `gw-verify.exe` next to the script, in server mode the server's `verifier-<target>` bundle entry, the registry copy of the script's own release, then minisign 2.0 or newer. A candidate is copied into a private temp dir (Administrators and SYSTEM only), hashed there, compared with the stamped value and run from there with an argument list. None matching stops the install with the version-mismatch message.

Server mode pins the certificate authority with a `System.Net.Http.HttpClient` whose `ServerCertificateCustomValidationCallback` is compiled with `Add-Type` (a PowerShell script block cannot run on the TLS thread). The callback accepts a chain only when the leaf matches the host name and a CA certificate in it has the pinned SubjectPublicKeyInfo SHA-256 (read from the DER, because .NET Framework cannot export it). The callback is scoped to that client; the process-wide `ServicePointManager` is never touched. TLS 1.3 works in Windows PowerShell 5.1 (.NET Framework 4.8) on Windows 11, which the test script exercises against a local `openssl s_server`; PowerShell 7 is not required. The token is read from `GW_ENROLL_TOKEN` or a secure prompt, sent only as `Authorization: Bearer` on the pinned client and to `gw-woven enroll` on standard input.

## Release install with enrollment

`-Enroll https://host:port -CaSha256 <fingerprint>` installs Woven from the release, verified as above, and then enrolls the host. `-RegistryBase <url>` makes that address the only download source (the stamped fallback is off). `-Enroll` is refused with `-Server`, with `-NoEnroll`, for the server component and without `-CaSha256`. The order is:

1. Check the arguments
2. Read the token from `GW_ENROLL_TOKEN` or a secure prompt
3. Check the server against the pin with the pinned client. No token is sent
4. Download, verify and install the release
5. Run `gw-woven enroll` with the token on standard input. A failure here leaves Woven installed and prints the command that retries only the enrollment

### Windows 10 and Server 2019

Schannel has TLS 1.3 from Windows 11 and Server 2022 (build 20348) on. The Woven listener accepts TLS 1.3 only, so on older builds:

| Path | Result |
| --- | --- |
| `-Server`, and the one-line command that downloads the script from the server | Does not work: both connect with Schannel |
| `-Enroll` | Expected to work. The script warns and skips step 3, because .NET cannot connect. The release download uses TLS 1.2 |
| `gw-woven` (enrollment and the running service) | Expected to work: it uses rustls with aws-lc-rs ([ADR 0001](adr/0001-tls-crypto-provider.md)), not Schannel, and checks the pin before it sends the token |

None of this is tested on Windows 10 or Server 2019; only Windows 11 x64 is validated. Without step 3, a wrong fingerprint is found only after Woven is installed: enrollment fails, the token is not sent and the script prints the retry command.

## Tests

- `just test-windows-packaging` (or `powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\ci\test-windows-packaging.ps1`): service SID against the value the helper computes, argument quoting, zip entries outside the target folder, manifest entry checks, `package-zip.ps1` against a fake release (stamps, identical scripts for both targets, bundle checks), and with `openssl` on `PATH` the pinned client against a local TLS 1.3 server (accepted pin, refused pin, refused host name)
- The same script covers `-Enroll` and `-RegistryBase` on a copy of `install.ps1` without the elevation check, with the download, the install and `gw-woven.exe` replaced: the refusals, the token asked before the download, the pin check and the token passed only on standard input
- It also checks that programs get standard input without a byte order mark, which Windows PowerShell adds on consoles with code page 65001 and which would become part of a password
- It runs the folder checks of `gw-setup.ps1` and the owner checks of both scripts, `Install-Server` and the Woven upgrade with a stand-in program in both PowerShells (the folder and `server.toml` appear after the firewall question; the update folder is prepared), and the registry cleanup of `uninstall.ps1` on a key below HKCU
- Rust: `HostHooks` and the SDDL, owner, install-kind and helper selection helpers in `service/windows.rs`, and the registration of a service with its recovery actions, which needs an account that may create services ([testing.md](testing.md#windows-packaging-tests))
- Real installs have no automated test, because they change the machine. Run the install test below. An upgrade with a running game server, server mode and updates from the web app need signed packages or test-key builds and are checked by hand ([how to verify](security/hardening-report.md#how-to-verify-after-a-change))

### Install test on a throwaway machine

Run it after a change to the installers or to `service install`, on a fresh Windows 11 and a fresh Windows Server virtual machine with a snapshot to go back to. It registers services, creates accounts and deletes Gameweaver data.

1. Put the server and Woven zips and setups of one version into a folder, and optionally those of a later version into a second one for the upgrade
2. In an elevated PowerShell:

   ```powershell
   powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\ci\test-windows-install.ps1 -PackageDir C:\packages -UpgradeDir C:\packages-next -ThrowawayMachine
   ```

For the script and then for the setup it checks that a key file of another user and, for the setup, a folder with other files are refused, makes an install fail halfway, runs it again, enrolls the host, kills both processes, upgrades (Woven without its update folder) and uninstalls. With both methods it then removes a setup install with `uninstall.ps1` and installs the zip. `-Method Script` or `-Method Setup` runs one of them, `-Shell pwsh.exe` runs `install.ps1` in PowerShell 7. It exits with 2 and changes nothing without `-ThrowawayMachine`, without elevation, in a pipeline or where it finds a service, folder, account or registry key of Gameweaver.

PSScriptAnalyzer is not installed on the development machine; run it on `packaging/windows` and `scripts/ci` before a release.

## NSIS installers

`packaging/windows/nsis/{woven.nsi,server.nsi,common.nsh,gw-setup.ps1}` build `gameweaver-<component>-<version>-<x86_64|aarch64>-setup.exe` with `makensis` on the Linux runner; no Windows host is needed to compile. `scripts/ci/package-nsis.sh <server|woven> <version> [--woven-bundle <dir>]` stages the binaries of `build:windows` (`dist/<target>/`), computes the service SID and runs `makensis -WX` per architecture. The setup layout is the zip layout above (the generated `THIRD_PARTY_LICENSES.md` is installed next to the binaries; the build fails without it), and `install-kind` holds `nsis`. The installer and uninstaller icon (`MUI_ICON`, `MUI_UNICON` in `common.nsh`) is `assets/brand/gameweaver-transparent.ico`. The icon is not embedded in `gw-server.exe` and `gw-woven.exe`, so Explorer shows the default executable icon for them.

| Input | Role |
| --- | --- |
| `-DVERSION`, `-DVERSION_NUM` | Release (`1.2.3`) or develop snapshot (`0.0.0-dev.<commit>`, `+` read as `.`); `VERSION_NUM` feeds the file version and the downgrade check. Any other pre-release builds nothing and exits 0 |
| `-DARCH`, `-DSTAGE`, `-DOUTFILE` | `x86_64` or `aarch64`, the staged files, the output path |
| `-DSERVICE_SID` | `S-1-5-80-...` of `Gameweaver<Component>` (what `sc showsid` prints), computed by `service_sid` in `package-nsis.sh`; used in the install dir DACL and the Woven privilege grants |
| `-DBUNDLE_DIR` | Server only: the signed Woven bundle, with the same checks as `package-tarball.sh` and `package-nfpm.sh` (`woven-bundle.json`, every listed file, with `REQUIRE_SIGNED_BUNDLE=1` its `.minisig2`); the server setup cannot be built without it |

Plugins are the ones NSIS ships (`nsExec`, `System`, `nsDialogs` through MUI2, `x64.nsh`, `FileFunc.nsh`, `WordFunc.nsh`); nothing third-party is pinned. The x86 stub runs on x64 and arm64 Windows (arm64 under emulation); the setup refuses a Windows of the other architecture (exit 3).

**Install flow** (`common.nsh`, `Section` bodies in the `.nsi` files):

1. `GwInit`: reads `/ALLOWDOWNGRADE=`, `/FIREWALL=`, `/SEED*=`; an existing install is found through `HKLM\Software\Gameweaver\<Component>` (`InstallDir`, `Version`, `VersionNumber`), a registered folder wins over the default and `/D=` elsewhere is refused (exit 6). Without that key the setup looks for an unfinished install, see below. A `VersionNumber` older than the installed one is refused (exit 2) unless `/ALLOWDOWNGRADE=1`, the only switch that lifts it (the update helper's rollback passes it)
2. `GwBegin`: checks the install dir, creates it and sets its DACL (`O:BAD:PAI` with SYSTEM and Administrators full, Users and the service read and execute) before any file is copied; then on upgrade runs `gw-<component>.exe service stop`, on a first install records the folder as unfinished; installs `Setup\gw-setup.ps1` (run only from that protected folder) and writes `install-kind`
3. The component's files; the server removes `woven-bundle\` completely on upgrade (service stopped) and extracts the new one. `GwInstallHelper` adds `UpdateHelper\bin\<version>\gw-update-helper.exe`; an upgrade skips it when that file exists, so the folder of a running helper is never touched
4. First install: Woven runs `gw-setup.ps1 -Action PrepareWoven` (accounts, `SeBatchLogonRight`, the service SID's two privileges, `service prepare` with the passwords on standard input and then `service install`, as `install.ps1` does); the server runs `WriteServerConfig` (only without a `server.toml`) and `gw-server.exe service install --helper <path>`, which also secures the data directories, creates the key-encryption key when absent and registers the helper service. Upgrade: Woven runs `service prepare-updates`, then `gw-update-helper.exe service install --component <c>` from the new folder repoints the helper service
5. `GwFinish`: `uninstall.exe`, the registry keys (including Apps and features), removal of the unfinished mark, `GwSeed`, `service start`. A start failure exits 7
6. Optional server section (`/FIREWALL=1` in silent mode, off by default): `netsh advfirewall firewall add rule` for the listener port read by `gw-setup.ps1 -Action ListenPort`, program-scoped to `gw-server.exe`. Silent runs without the switch create no rule

**Unfinished installs** (`GwInspectUnregistered`): until `GwFinish`, the value `Unfinished` of the component's key, which only administrators can write, holds the install folder. The setup decides by it, the service and the program file:

| Service | Program in the folder | Result |
| --- | --- | --- |
| Runs the program in this folder, and `Unfinished` names the folder | Any | Finish the install with the steps of an upgrade |
| Any other | Any | Refused (exit 6): a zip install, or an install in another folder |
| None | In the default folder, or in the folder `Unfinished` names | Start the first install over, also after a failed zip install |
| None | In any other folder | Refused (exit 6) |

**Install folder** (`gw-setup.ps1 -Action CheckInstallDir` and `SecureInstallDir`): the folder page (when it is left), silent runs and step 2 refuse a folder (exit 6) that is a link or lies below one, is not a plain path on a local drive, belongs to another user or is not empty. Only the default folder, the folder `Unfinished` names and a registered install may hold files. The script runs from `$PLUGINSDIR`, never from the install folder, and no program in the folder runs before the check. It cannot see whether other users may rename a folder above the chosen one, so a folder outside Program Files needs parents that only administrators can change.

The setup never deletes what it finds: files are overwritten, and only the server's `woven-bundle\` is replaced as a whole. `install.ps1` removes the mark when it takes over an unfinished setup. The folder page is not shown when an install exists.

**Rollback seed** (`GwSeed`): the setup runs `gw-update-helper.exe seed-package --component <c> --package <this setup>` with `--sums <SHA256SUMS next to the setup>` (or `--bundle-manifest woven-bundle.json` next to a Woven setup), or the files named by `/SEEDSUMS=`, `/SEEDMANIFEST=` and `/SEEDSIG=`. The helper verifies the signature and the listing and caches the setup in its work dir ([ADR 0004](adr/0004-privileged-update-helper.md#seeding-the-installed-package)). Nothing next to the setup, or a failed seed, only warns and names the command. A setup started from the helper's own work dir (`%ProgramData%\Gameweaver\UpdateHelper`, which is what self-update and rollback do) skips the seed because the helper keeps the package of a confirmed update itself. `install.ps1 -Kind nsis` runs the setup from a private folder without the manifest next to it, so it passes `/SEEDMANIFEST=` and `/SEEDSIG=` (quoted) with the `woven-bundle.json` and signature it verified with the checker (downloaded from the server, or given with `-BundleManifest`); the files stay in the private folder until the setup exits. An unverified `-InstallerPath` (no `-BundleManifest`) gets no seed switches.

**Uninstaller** (`uninstall.exe`, the same `common.nsh`): refuses a folder other than the registered one (exit 6). Woven lists the game server supervisors below `%ProgramData%\Gameweaver\Woven` (`gw-setup.ps1 -Action ListGames`) and stops them only after a confirmation; silent runs need `/STOPSERVERS=1` (exit 4 otherwise). It stops both services, runs `service uninstall` of the helper and the component, removes the server's firewall rule, the files the setup wrote (every `File` of the `.nsi` needs a `Delete` in `common.nsh`; the NSIS test compares them) and the registry keys. Folders are removed only when they are empty, so files of others stay, and the log names a folder that was kept. Configuration and data are kept unless the user agrees or `/PURGE=1` is given (the paths `uninstall.ps1 -Purge` deletes, plus the Woven accounts).

**Exit codes**: 0 done, 1 canceled, 2 downgrade refused, 3 wrong architecture, 4 game servers running, 5 a step failed, 6 another install, or a folder that is refused, 7 service did not start.

**Tests**: `scripts/ci/tests/package-nsis.sh` runs the input checks (no bundle for the server, a bundle for Woven, invalid version, missing listed file, unsigned bundle with `REQUIRE_SIGNED_BUNDLE=1`, pre-release skipped), the preflight with fake `makensis` 3.10 (refused) and 3.11 and 3.13 (accepted), the service SID values, that the uninstaller deletes every installed file and never the whole folder, and, with `makensis` 3.11 or newer on `PATH`, real builds of all four setups from stand-in binaries (identical inputs give identical bytes). It runs in `package:nsis-woven` first. Run it locally in the pipeline image if `makensis` is not installed. Installing, upgrading and uninstalling are checked with the [install test](#install-test-on-a-throwaway-machine); the pipeline cannot run them.

The server setup is built by a job in `package.yml` after the Woven bundle is signed; `package:nsis-woven` in `build.yml` builds the Woven setups that are bundle inputs ([ci.md](ci.md#windows-installers)).
