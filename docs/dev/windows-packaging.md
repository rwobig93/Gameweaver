# Windows packaging

Audience: contributors and maintainers.

The Windows zip install is `packaging/windows/install.ps1` and `uninstall.ps1` plus the `gw-server service` and `gw-woven service` commands. This page describes the layout they create, how the scripts verify what they install and how to test them. The guided installer (NSIS) shares the layout.

## Files

| Path | Role |
| --- | --- |
| `packaging/windows/install.ps1` | Install, upgrade and server mode for Woven (`-Server`); also forwards `-Uninstall` to `uninstall.ps1` |
| `packaging/windows/uninstall.ps1` | Stops game servers (Woven), removes services and program files, `-Purge` for data |
| `scripts/ci/package-zip.ps1` | Builds `gameweaver-<component>-<version>-<target>.zip` and stamps `install.ps1` |
| `scripts/ci/test-windows-packaging.ps1` (`just test-windows-packaging`) | Unelevated tests of the script helpers, the pinned client and the packaging |
| `crates/gw-server/src/service/windows.rs` | SCM entry point and `gw-server service install\|uninstall\|start\|stop\|status` |
| `crates/gw-woven/src/service/windows.rs` | The same for Woven, plus `service prepare` |

## Layout

| What | Path | Access |
| --- | --- | --- |
| Program files | `%ProgramFiles%\Gameweaver\<Server\|Woven>` | SYSTEM and Administrators full; Users and the service SID read and execute, inherited, nothing else |
| Install kind | `<install>\install-kind` containing `zip`, written once by `service install` (or by the installer) | owner Administrators; SYSTEM and Administrators full, the service read |
| Update helper | `<install>\UpdateHelper\bin\<version>\gw-update-helper.exe`; the helper service points at the newest | inherited from the install dir; the helper deletes other version dirs when it starts |
| Server bundle | `<install>\woven-bundle\`, replaced as a whole by rename | inherited from the install dir |
| Server config and key | `%ProgramData%\Gameweaver\server.toml`, `%ProgramData%\Gameweaver\kek` | SYSTEM and Administrators full, the service read |
| Server data and logs | `%ProgramData%\Gameweaver\data`, `...\logs` (or the paths in `server.toml`) | SYSTEM and Administrators full, the service modify, protected |
| Update spool | `%ProgramData%\Gameweaver\Server\updates` | SYSTEM and Administrators full, the service modify; the `Server` parent gives the service read and execute only |
| Woven data | `%ProgramData%\Gameweaver\Woven` | see [woven.md](woven.md) |

Every directory `service install` creates gets a protected DACL and Administrators as owner. A directory that exists already must be owned by SYSTEM, Administrators or `TrustedInstaller` or the install stops (any user can create folders in `%ProgramData%`). The spool is deliberately outside `paths.data_dir`: the helper opens it by path chain without following reparse points ([ADR 0004](adr/0004-privileged-update-helper.md#spool-rules)), so the server's own data directory, which it may reorganise, must not be on that chain. The KEK is generated in an elevated shell, so `service install` re-applies its DACL to add read for the service SID; the default owner-and-administrators DACL would lock the service out.

The install dir ACL is the whole protection of the binaries: the service accounts never get write access, so a compromised service cannot replace itself. `install.ps1` sets it with SDDL before the first file is copied and every file inherits it.

## Service registration

`gw-server service install` and `gw-woven service install` register `GameweaverServer` and `GameweaverWoven`: own process, delayed automatic start, virtual account `NT SERVICE\<name>`, restart after 10, 30 and 60 s (also for service-specific exit codes), unrestricted service SID. The server runs `gw-server run --windows-service`; `service::HostHooks` carries the stop request and the ready signal from the SCM thread into the run loop, so the stop cancels the same shutdown token as Ctrl+C. The helper services are registered by `gw-update-helper service install --component <c>` from the newest `UpdateHelper\bin\<version>`; an upgrade runs the same command from the new version dir, which repoints the service.

Woven also needs the game and SteamCMD accounts. `install.ps1` creates the local users with random passwords (`Set-LocalUser` resets them on a fresh install), grants `SeBatchLogonRight` to the accounts and `SeAssignPrimaryTokenPrivilege` and `SeIncreaseQuotaPrivilege` to the Woven service SID through `LsaAddAccountRights` (ADR 0003), then pipes both passwords to `gw-woven service prepare` on standard input. `prepare` calls `prepare_layout` and `prepare_steam_layout` and stores the passwords with `GameCredential::store`. Passwords never reach a command line, a file or the console.

## Verification

`install.ps1` is stamped by `package-zip.ps1` on single lines ending in `# stamp:<name>`: the version, the registry location and package name, the two release public keys and the SHA-256 and size of the `gw-verify.exe` of both Windows targets. The x64 and arm64 zips therefore carry byte-identical scripts, and an unstamped script (the repository copy) refuses to download.

The checker is chosen in this order: `-Verifier`, `gw-verify.exe` next to the script, in server mode the server's `verifier-<target>` bundle entry, the registry copy of the script's own release, then minisign 2.0 or newer. A candidate is copied into a private temp dir (Administrators and SYSTEM only), hashed there, compared with the stamped value and run from there with an argument list. None matching stops the install with the version-mismatch message.

Server mode pins the certificate authority with a `System.Net.Http.HttpClient` whose `ServerCertificateCustomValidationCallback` is compiled with `Add-Type` (a PowerShell script block cannot run on the TLS thread). The callback accepts a chain only when the leaf matches the host name and a CA certificate in it has the pinned SubjectPublicKeyInfo SHA-256 (read from the DER, because .NET Framework cannot export it). The callback is scoped to that client; the process-wide `ServicePointManager` is never touched. TLS 1.3 works in Windows PowerShell 5.1 (.NET Framework 4.8) on Windows 11, which the test script exercises against a local `openssl s_server`; PowerShell 7 is not required. The token is read from `GW_ENROLL_TOKEN` or a secure prompt, sent only as `Authorization: Bearer` on the pinned client and to `gw-woven enroll` on standard input.

## Tests

- `just test-windows-packaging` (or `powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\ci\test-windows-packaging.ps1`): service SID against the value the helper computes, argument quoting, zip entries outside the target folder, manifest entry checks, `package-zip.ps1` against a fake release (stamps, identical scripts for both targets, bundle checks), and with `openssl` on `PATH` the pinned client against a local TLS 1.3 server (accepted pin, refused pin, refused host name)
- Rust: `HostHooks` and the SDDL, install-kind and helper selection helpers in `service/windows.rs`
- Elevated runs (service registration, ACLs, SCM, real upgrade with a running game server, server mode against a test server) are owner checks, because they need an elevated session and, for signed paths, test-key builds

PSScriptAnalyzer is not installed on the development machine; run it on `packaging/windows` and `scripts/ci` before a release.
