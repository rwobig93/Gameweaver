# Updates

Audience: people who run a Gameweaver server or a host with Woven

Gameweaver and Woven install their own updates through a small separate program, the update helper. This page explains how to update and roll back the server from the web UI, what the update check contacts, how to back up and restore the database, what the helper is allowed to do, where it keeps its records and how to recover after an interrupted update.

## Update the server from the web UI

You need the `system.update` permission (Admins have it). Apply and Rollback ask for a fresh MFA code when you use MFA.

1. Open **Admin > Updates**. The page shows the running version, how the server was installed and the latest release the last check found
2. Press **Check now** to look for a release immediately, or wait for the check that runs every 12 hours
3. Read the release notes, then press **Apply**. The page lists what happens before it starts and refuses early, before anything is downloaded or stopped, when the update cannot run
4. Follow the progress: download, maintenance, database snapshot, hand-over to the helper, install, health check and confirmation. The page reconnects by itself while the server restarts
5. When the page shows **Confirmed**, the update is done. When it shows **Rolled back**, the previous version is running again and the reason is shown

While an update or rollback runs, the server is in maintenance mode: pages and reads keep working, but changes are refused with "the server is being updated", background jobs pause and Woven hosts hold their reports until the server is back.

### What the update check contacts

The check downloads two files over HTTPS: the release manifest at `updates.manifest_url` and its signature next to it (`<url>.minisig2`). Nothing about your server is sent: no telemetry, no install id, no usage data. A manifest whose signature or content fails verification is ignored and the holders of `system.update` get a notification. The check is on by default; turn it off with `updates.check_enabled` in **Admin > Settings > Updates**, and then nothing is fetched at all.

When a newer version is found, everyone with `system.update` gets an `update_available` notification once per version, in the channels they chose in their notification preferences.

### Where releases live

Releases are published in the Gameweaver project's package registry on its GitLab server, where `<registry>` is `https://<gitlab-host>/api/v4/projects/<project id>/packages/generic`:

| Address | Content |
| --- | --- |
| `<registry>/gameweaver-latest/stable/manifest.json` | The newest release's manifest and, next to it, its signature. Release builds check this address by default |
| `<registry>/gameweaver/<version>/<file>` | Every file of a release. Files never change once published |

The project's **Deploy > Releases** page lists each version with its release notes and a link to every file. To check somewhere else, for example a mirror, set `updates.manifest_url` in **Admin > Settings > Updates**; the manifest and its files still have to be signed with the release keys.

### Install kinds

| Installed with | In-app update |
| --- | --- |
| `.deb` or `.rpm` package | Yes. The new package and the matching `gameweaver-update-helper` package are installed together |
| Linux tarball (`install.sh`) | Yes |
| Windows zip (`install.ps1`) or installer | Yes |
| Docker image | No. Pull the new image by digest and recreate the container, see [Docker](#upgrade-a-docker-install) |
| Anything else (built from source, copied by hand) | No. Update it the way you installed it |

The install kind comes from the installer's `install-kind` file, which only root or Administrators can write.

### Automatic install

With `updates.auto_install` on, the update check installs a new release by itself. It never installs a version that failed on this server before, and on PostgreSQL it installs only when a database snapshot can be taken (it never gives the acknowledgement below for you).

### PostgreSQL client tools

On PostgreSQL the snapshot needs `pg_dump` and `pg_restore` of the same major version as the database server (or newer). The server uses them only from `updates.pg_bin_dir` in the config file or from `PATH` directories owned by root (Administrators on Windows) and not writable by others. The database role must own Gameweaver's schema and be allowed to create schemas in the database.

When the tools or privileges are missing, Apply explains what is missing, with the version found and the version needed. You can then either install the tools (for example `postgresql-client-16`) and check again, or tick **I understand a rollback will not restore the database** to update without a snapshot. That acknowledgement is recorded in the audit log as `update.ack_no_db_rollback`.

SQLite needs nothing extra.

## Woven updates for hosts

Every server install carries the signed Woven installers of its own release, the Woven bundle. By default hosts update to that bundled version, so the server needs no internet access for Woven updates and hosts stay on the server's release.

Choose where hosts get Woven updates with `updates.woven_source` in **Admin > Settings > Updates** (needs `system.update`; a fresh MFA code when you use MFA):

| `updates.woven_source` | Hosts are offered | "Update available" means |
| --- | --- | --- |
| `server` (default) | The Woven bundled with this server | The host runs an older Woven than this server, and the bundle has a package for the host's install kind and system |
| `release` | The latest Woven release from the update manifest | The update check found a newer Woven release with a package for the host; needs `updates.check_enabled` |

A host that already runs a newer Woven than the target (for example after a server rollback) is shown as newer, never offered a downgrade. Hosts whose Woven was not installed by an installer cannot update themselves.

### Where the bundle lives

| Server installed with | Bundle folder |
| --- | --- |
| Linux tarball | `/opt/gameweaver/share/woven-bundle/` |
| `.deb` or `.rpm` package, Docker image | `/usr/share/gameweaver/woven-bundle/` |
| Windows zip or installer | `%ProgramFiles%\Gameweaver\Server\woven-bundle\` |
| Anything else | None, unless `updates.woven_bundle_dir` is set in the config file |

The folder is owned by root (Administrators on Windows) and replaced together with the server by installs, updates and rollbacks. When the server starts, it checks the bundle in the background: the signature of `woven-bundle.json`, that it is for this server's version, and the size and SHA-256 of every file. **Admin > Updates** shows the result under **Woven for hosts**. A missing or failed bundle offers nothing from it, and everyone with `system.update` gets a notification. Woven, the update helper and the install scripts check the signature and the files again themselves.

### Release fallback

With `updates.woven_release_fallback` on, a host the bundle cannot serve (bundle missing, bundle failed its check, or no package for the host) is offered the latest Woven release instead. It is off by default. It only offers the release the update check already found, so it also needs `updates.check_enabled`; the server downloads that release's package from the release server only when you push it to a host. A fallback target can be newer than this server. While hosts use it, **Admin > Updates** shows "Release fallback in use for N hosts" with the reason, and everyone with `system.update` is told once. With `updates.woven_source` set to `release` the setting has no effect.

### Update Woven on a host

On a host's page, **Update Woven to <version>** shows where the version comes from: "Bundled with this server", "Latest release" or "Latest release (fallback)" with the reason the bundle cannot be used. It needs `host.manage` on the host and, when you use MFA, a fresh code (`auth.stepup.updates`). The confirmation says what happens:

- running game servers keep running and are re-attached by the new Woven; a new shim version is used from each server's next restart
- Woven first waits up to 15 minutes for running commands such as installs, updates and backups; if they are still running then, the update fails with `busy` and nothing changes
- a version the host already failed or rolled back needs an extra confirmation
- a release target can be newer than this server
- a **Release notes** link opens the notes of the target version in a new tab; it comes from the signed manifest and is left out when the manifest has none

The page then follows the update: verifying, downloading, staging, restarting. It succeeds when the host reconnects with the new version, fails when the host comes back on the old one, and expires after 15 minutes without either.

On the hosts list, **Update Woven** pushes several hosts in stages of N at a time (5 by default). Each host gets its own target and package; hosts without an available update are listed as skipped with the reason, hosts that already failed a version are skipped, and a stage that fails stops the next ones. The dialog links the release notes of each target version when the manifest has them. The page must stay open while the stages run.

How the server gets the package depends on the source. From the bundle, nothing is downloaded from the internet. From a release (the source `release` or the fallback), the server downloads the package from the release server after the push, checks its size and SHA-256 against the signed manifest, keeps only the newest version in `<data dir>/woven-release/`, and checks the file again on every download. Either way the host downloads the package from the server over its own certificate, only while its update runs, and Woven and the update helper check the signature, the hash, the version (never older than one they already saw) and that the package is for their own install kind and system.

### What a Woven rollback restores

The update helper keeps the previous Woven and a copy of Woven's settings database (`woven.db`: queued results, local secrets, settings) taken just before the update. If the new Woven does not report healthy within 6 minutes, the helper puts the previous Woven back and Woven restores that copy before it starts. The runtime database (`runtime.db`: running servers, their launch secrets and the command journal) is never copied or restored, so the previous Woven still re-attaches every running game server, including servers started by the new version. The host's page and the update's activity show the rolled back version and the reason, and the version is marked as failed on that host.

For `.deb`, `.rpm` and Windows installer hosts, the helper rolls back by reinstalling the previous package, so it needs that package in its records; without it the update is refused before anything stops. See [keep the installed package for rollbacks](#keep-the-installed-package-for-rollbacks).

### Automatic Woven updates

With `updates.woven_auto_update` on (off by default; needs `system.update` and, when you use MFA, a fresh code), the server pushes the Woven bundled with it to hosts after a confirmed server update:

1. The server runs the new version, its update is confirmed (or, after an upgrade outside the web UI, it started and passed its readiness check), and the bundle is verified.
2. It waits 30 minutes from its start on that version, so you can roll the server back first. Turning the setting on later starts at once.
3. It pushes one canary host. Once a host succeeded, it pushes up to 5 hosts at a time, each batch after the previous one finished.
4. A failed or expired update pauses the rollout and everyone with `system.update` gets a notification. **Resume** or **Cancel** it under **Automatic Woven updates** in **Admin > Updates**. A host that was `busy` goes to the end of the queue, three tries at most.

Only enabled, online hosts whose target is the bundled version are pushed; hosts on a release or fallback target, hosts that already failed the version, and newer or up-to-date hosts are listed as skipped with the reason. Hosts that come online later, including newly added ones with an older Woven, are queued while the rollout is open. Nothing is pushed in maintenance, while a server update or rollback runs, after a server rollback, or with `updates.woven_source` set to `release`. Turning the setting off cancels the queued hosts and lets running updates finish. A server restart does not lose the rollout: its queue is kept in the database, hosts already pushed are not pushed again, and the rollout continues when the hosts reconnect (or stays cancelled if you turned the setting off meanwhile). Automatic pushes are audited with the actor `system` and the reason `auto_update`, and reach hosts of every owner.

## Roll back an update

After a confirmed update, **Rollback** on the Updates page puts the previous version back:

- Within 7 days of the update, the rollback also restores the database snapshot taken before the update. Changes made since then are undone, except the audit log, which keeps everything
- After 7 days, the snapshot is no longer offered. When the update did not change the database schema, you can still roll back the program only, after ticking the acknowledgement. When it did change the schema, rollback is not offered because the old version cannot start on the newer database; restore a [backup](#back-up-and-restore-the-database) instead

After a restore with a snapshot:

- Everyone is signed out, and API tokens revoked after the snapshot stay revoked
- The Updates page lists the account and permission changes the restore undid (new users, role and permission changes, MFA and token changes) so you can make them again. Dismiss the list when you are done
- Woven hosts send again what they reported since the snapshot

A failed update rolls back by itself in the same way.

## Upgrade a Docker install

1. Read the release notes for the image digest of the new version
2. Pull the image by digest:

```bash
docker pull <image>:<version>@sha256:<digest>
```

3. Recreate the container with the same volumes and environment (with Compose, change the image line and run `docker compose up -d`)

Back up the database first: the container has no automatic rollback. The full steps, with the compose file, are in [install the server with Docker](install-server-docker.md).

## Back up and restore the database

`gw-server backup` writes a copy of the database: accounts, roles, servers, runtime settings and the audit log. It works while the server runs and writes a second file, `<file>.json`, with the checksum.

```bash
sudo -u gameweaver gw-server backup --out /var/backups/gameweaver/db-2026-12-19.sqlite3
```

The backup does not contain the config file or the key-encryption key. Stored secrets, such as SMTP passwords, can only be read with the same key, so back up the key file (see [configuration](configuration.md)) separately and keep it safe.

To restore, stop the server, then run:

```bash
sudo -u gameweaver gw-server restore --from /var/backups/gameweaver/db-2026-12-19.sqlite3 --yes
```

Restore refuses while something answers on the server's HTTP address. Like a rollback, it keeps the audit entries written since the backup, signs everyone out, revokes again the API tokens revoked since the backup and prints the account changes it undid. On PostgreSQL both commands need the client tools described above.


## How an update is applied

1. The server or Woven downloads a signed release and checks it
2. It places the release in its update folder and starts its update helper
3. The helper checks the signature again with its own copy of the release keys, and refuses anything older than a release it has already seen
4. The helper keeps a copy of the installed version, stops the service, installs the update and starts the service again
5. The service reports that it is healthy on the new version. The update is then confirmed

If the service does not report healthy in time (2 minutes for the server, 6 minutes for Woven), the helper puts the previous version back. When the update included a database snapshot, the service restores it first. The failed version is remembered and not installed automatically again.

## What runs with administrator rights

The helper is the only part of Gameweaver that runs as `root` (Linux) or `SYSTEM` (Windows). The server and Woven run as their own limited accounts.

| | Linux | Windows |
| --- | --- | --- |
| Helper | `gameweaver-update@server.service`, `gameweaver-update@woven.service` | Services `GameweaverUpdateServer`, `GameweaverUpdateWoven` |
| Who may start it | Only the account of that component (`gameweaver` or `gameweaver-woven`), through a polkit rule | Only that component's service (`NT SERVICE\GameweaverServer` or `NT SERVICE\GameweaverWoven`) |

- Each component can start only its own helper and cannot pass it any options
- The helper installs only releases signed with the Gameweaver release keys, of the same package type that is installed (for example a `.deb` on a `.deb` install)
- The helper only reads the component's update folder; it never writes there

## Where the helper keeps its records

| | Linux | Windows |
| --- | --- | --- |
| Helper records and log (`helper.log`) | `/var/lib/gameweaver-update/server/`, `/var/lib/gameweaver-update/woven/` | `C:\ProgramData\Gameweaver\UpdateHelper\server\`, `C:\ProgramData\Gameweaver\UpdateHelper\woven\` |
| Status the service reads | `/var/lib/gameweaver-update/status/` | `C:\ProgramData\Gameweaver\UpdateHelper\status\` |

Only `root` or Administrators can read the helper records. Do not edit them: they hold the list of releases already seen, which protects against installing an old release.

## Keep the installed package for rollbacks

A `.deb` or `.rpm` install rolls an update back by reinstalling the package of the version that ran before, and the update helper never downloads anything. It keeps that package in its records folder (`installed/`):

- `install.sh --kind deb` or `--kind rpm`, from the server or from an offline copy with `--bundle-manifest`, puts the package it installed there after the helper checked it against the signed bundle manifest
- every confirmed update keeps the package it installed, and a rollback keeps the restored one
- the Windows setup program (`gameweaver-<component>-<version>-<arch>-setup.exe`) keeps itself there when `SHA256SUMS` and `SHA256SUMS.minisig2` sit in its folder (for Woven, `woven-bundle.json` and its signature work too), checked by the helper in the same way; without them it only says so in its log
- after you install or upgrade a package yourself (`apt install ./...`, `dnf install ./...`, `rpm -U`, or `install.sh --from-file` without a manifest), put it there yourself

Download the release's `SHA256SUMS` and `SHA256SUMS.minisig2` into the folder with the package, then run:

```bash
sudo /usr/libexec/gameweaver/gw-update-helper seed-package --component woven --package ./gameweaver-woven-<version>-amd64.deb --sums ./SHA256SUMS
```

On Windows, run the helper from the newest folder below `%ProgramFiles%\Gameweaver\<Server or Woven>\UpdateHelper\bin` in an elevated prompt, with the setup file as the package:

```powershell
& "$env:ProgramFiles\Gameweaver\Woven\UpdateHelper\bin\<version>\gw-update-helper.exe" seed-package --component woven --package .\gameweaver-woven-<version>-x86_64-setup.exe --sums .\SHA256SUMS
```

Use `--component server` and the server package on a server. The helper checks the signature of `SHA256SUMS` with its own release keys, that it lists the package and that the package is the installed version, then copies it into its records; anything else is refused and nothing is kept. For Woven, the server's signed bundle manifest also works (`--bundle-manifest woven-bundle.json` instead of `--sums`) when it is for the installed version. Run it while no update is running.

Without the package, an update of the host is refused before anything stops, and the reason names this command. A server with internet access also downloads its previous package from the release server when it updates itself. Development snapshots have no signed `SHA256SUMS`, so their packages cannot be kept and package updates of a snapshot install are refused. Tarball and zip installs need nothing: the helper copies the installed files before each update.

## Recover from an interrupted update

If the machine lost power or the helper was stopped during an update, start the helper again. It finishes the update or puts the previous version back; it never leaves a half-installed version.

On Linux, for the server:

```bash
sudo systemctl start gameweaver-update@server.service
```

For Woven:

```bash
sudo systemctl start gameweaver-update@woven.service
```

On Windows, in an Administrator PowerShell, for the server:

```powershell
sc.exe start GameweaverUpdateServer
```

For Woven:

```powershell
sc.exe start GameweaverUpdateWoven
```

Read what the helper did on Linux:

```bash
sudo journalctl -u gameweaver-update@server.service -n 50
```

On Windows, read `helper.log` in the helper records folder.

## Troubleshooting

| Symptom | Cause | Fix |
| --- | --- | --- |
| The update was refused and nothing changed | The release failed a check: bad signature, older than a release already seen, or a package of another type | Read the reason in the helper log; download the release again |
| The update was refused because the installed package is not in the update helper's cache | A `.deb` or `.rpm` was installed or upgraded by hand, so the helper has nothing to roll back to | Run the `seed-package` command from [keep the installed package for rollbacks](#keep-the-installed-package-for-rollbacks), then update again |
| The update was rolled back | The service did not report healthy on the new version | Check the service log for the new version's startup error; the failed version is skipped by automatic updates |
| Apply says `pg_tools_missing` or `pg_restore_not_permitted` | PostgreSQL client tools of the database's major version are missing or untrusted, or the role cannot recreate the schema | Install the tools and set `updates.pg_bin_dir`, fix the role, or update with the acknowledgement; see [PostgreSQL client tools](#postgresql-client-tools) |
| The server does not start after a rollback and its log says restoring the database snapshot failed | A PostgreSQL restore was interrupted after Gameweaver renamed its schema aside; the data sits in a `<schema>_pre_restore_<time>` schema | Start the server again: it renames the schema back before retrying the restore. If it still fails, run `ALTER SCHEMA "<schema>_pre_restore_<time>" RENAME TO "<schema>"` as the database owner and start it |
| Apply or restore says `database.pg_schema` is `public` | Restoring renames the schema aside and drops the old one, which would take other applications' objects in `public` with it | Move Gameweaver to a dedicated schema (the default is `gameweaver`) before updating |
| Apply says the version failed on this server before | An earlier update to it rolled back | Read the earlier reason on the Updates page; confirm to try it again |
| The server stays in maintenance after a restart | The helper's attempt is still open | Wait for the health check, or start the helper as described below |
| The update failed and Woven is stopped | Restoring Woven's database snapshot failed, so Woven was not started on a database it cannot use | Read the helper and Woven logs, then start Woven again once the cause is fixed |
| **Woven for hosts** shows the bundle as missing | The install has no bundle folder (a hand-copied or development build), or it was removed | Reinstall the server package, or set `updates.woven_bundle_dir` to a folder holding the bundle of this exact version |
| **Woven for hosts** shows the bundle as invalid | A bundle file was changed, the bundle is from another release, or it is signed by a key this server does not trust | Reinstall the server package; the reason names the file or check that failed. A file changed while the server runs marks the bundle `bundle_changed` until the next start |
| Hosts are offered a Woven newer than the server | The release fallback is on and the bundle cannot serve them | Fix the bundle, or turn `updates.woven_release_fallback` off |
