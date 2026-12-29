# Download and check a release

Audience: people who install and run Gameweaver.

This page lists the release files and shows how to check them before you run them.

## Get the files

| Where | Address |
| --- | --- |
| GitHub releases | `https://github.com/rwobig93/Gameweaver/releases` |
| GitLab releases, the second source | `https://gitlab.wobig.tech/applications/gameweaver/-/releases` |

Download into one folder:

1. The file for your system (table below)
2. `SHA256SUMS`
3. `SHA256SUMS.minisig2`
4. `gameweaver-verify-<X.Y.Z>-<target>`, the signature checker

`<X.Y.Z>` is the release number. `<target>` is one of these:

| System | `<target>` |
| --- | --- |
| Linux x86_64 | `x86_64-unknown-linux-musl` |
| Linux aarch64 | `aarch64-unknown-linux-musl` |
| Windows x64 | `x86_64-pc-windows-msvc` (the checker ends in `.exe`) |
| Windows on ARM | `aarch64-pc-windows-msvc` (the checker ends in `.exe`) |

| You want | File |
| --- | --- |
| Server or Woven, Linux tarball | `gameweaver-<server or woven>-<X.Y.Z>-<target>.tar.gz` |
| Server or Woven, Windows zip | `gameweaver-<server or woven>-<X.Y.Z>-<target>.zip` |
| Windows setup program | `gameweaver-<server or woven>-<X.Y.Z>-x86_64-setup.exe` or `-aarch64-setup.exe` |
| `.deb` package | `gameweaver-<server or woven>-<X.Y.Z>-<amd64 or arm64>.deb` and `gameweaver-update-helper-<X.Y.Z>-<amd64 or arm64>.deb` |
| `.rpm` package | `gameweaver-<server or woven>-<X.Y.Z>-<x86_64 or aarch64>.rpm` and `gameweaver-update-helper-<X.Y.Z>-<x86_64 or aarch64>.rpm` |
| Install script, Linux or Windows | `install.sh` or `install.ps1` |

The install scripts download and check the release files themselves. Releases made before the scripts were published do not have them. Check a script like any other file before you run it.

A file of a release is also at these addresses:

```text
https://github.com/rwobig93/Gameweaver/releases/download/v<X.Y.Z>/<file>
https://gitlab.wobig.tech/api/v4/projects/111/packages/generic/gameweaver/<X.Y.Z>/<file>
```

## Server container image

| Registry | Image |
| --- | --- |
| GitHub | `ghcr.io/rwobig93/gameweaver:<X.Y.Z>` |
| GitLab | `registry.gitlab.wobig.tech/applications/gameweaver/server:<X.Y.Z>` |

An `<X.Y.Z>` tag never changes. `latest-v0` follows the newest release of major version 0.

## Check on Linux

Check the signature first:

```bash
chmod +x gameweaver-verify-<X.Y.Z>-x86_64-unknown-linux-musl
```

```bash
./gameweaver-verify-<X.Y.Z>-x86_64-unknown-linux-musl verify SHA256SUMS SHA256SUMS.minisig2
```

It prints the signer's key id and exits with 0 when the signature is valid. Then check the files:

```bash
sha256sum --check --ignore-missing SHA256SUMS
```

Every file you downloaded must show `OK`. If a check fails, delete the files and download them again. Do not install them.

## Check on Windows

Check the signature first:

```powershell
.\gameweaver-verify-<X.Y.Z>-x86_64-pc-windows-msvc.exe verify .\SHA256SUMS .\SHA256SUMS.minisig2
```

It prints the signer's key id and exits with 0 when the signature is valid. Then compare the hash of your file with its line in `SHA256SUMS`:

```powershell
Get-FileHash .\<file> -Algorithm SHA256
```

```powershell
Select-String -Path .\SHA256SUMS -SimpleMatch "<file>"
```

The two hashes must be the same. If a check fails, delete the files and download them again. Do not install them.

## Check with minisign (optional)

The checker comes from the same release as the files. For an independent check, use minisign 2.0 or newer with [release-signing.pub](../../keys/release-signing.pub):

```bash
minisign -V -m SHA256SUMS -x SHA256SUMS.minisig2 -p release-signing.pub
```

Older minisign versions cannot read `.minisig2` files.

## Check an rpm signing key

Release `.rpm` packages are GPG-signed. `.deb` packages are not signed, so check them against `SHA256SUMS`. Download `RPM-GPG-KEY-gameweaver`, check it like the other files, then compare its fingerprint: `C97C 0EA2 7FFD 3905 E5EF  8E1A 6AE0 C302 FC40 B443`.

## Windows warnings

Gameweaver programs are not code signed.

- SmartScreen shows "Windows protected your PC". Check the file as above, then choose **More info** and **Run anyway**
- Smart App Control blocks unsigned programs, including the signature checker. Turning it off cannot be undone. Gameweaver has not been tested with it
- AppLocker or WDAC policies of an organization apply too. Allow `%ProgramFiles%\Gameweaver`. The installer runs the checker from a temporary folder, so a policy that blocks `%TEMP%` blocks the check

## Next steps

Install on [Linux](install-server-linux.md), [Windows](install-server-windows.md) or [a game host](install-woven.md).

Back to the [user guide](README.md).
