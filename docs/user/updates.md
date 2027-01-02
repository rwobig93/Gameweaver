# Updates

Audience: people who run a Gameweaver server or a host with Woven.

This page shows how to update and roll back Gameweaver and Woven, and where updates come from.

## Version 0.1.0 cannot be updated

Later versions need a fresh installation of the server and of every host. They do not read the data of 0.1.0:

- An update from 0.1.0 rolls back by itself, or the server does not start. The log says that a fresh installation is needed. The old database is left unchanged
- A host with Woven 0.1.0 cannot connect to a newer server. Its log says that the server requires a newer Woven
- A catalog exported by 0.1.0 cannot be imported

To move to a newer version:

1. Copy the worlds and game server files you want to keep to a place outside the Gameweaver folders. Uninstalling Woven with its data deletes them
2. Uninstall Woven on every host with its data, see [uninstall Woven](install-woven.md#uninstall)
3. Uninstall the server with its data, see [Linux](install-server-linux.md#uninstall) or [Windows](install-server-windows.md#uninstall). With Docker, start with an empty `data` folder. With PostgreSQL, use an empty database
4. Install the new version, then add your hosts, games and servers again

Update normally from every later version.

## Version 0.5.0 and the web port

The web page and API moved from port 8080 to port 7080. Check this before you update:

| Install | After the update |
| --- | --- |
| Windows | Port 7080, unless `server.toml` sets `http.bind` |
| `.deb` or `.rpm`, `server.toml` never changed | Port 7080 |
| `.deb` or `.rpm`, `server.toml` changed | The port `http.bind` sets. Without that line, 7080 |
| Linux tarball | The port `http.bind` sets, which is 8080 in the installed `server.toml`. Without that line, 7080 |
| Docker | The container listens on 7080, so the port line in `compose.yaml` must end in `:7080` |

- To stay on 8080 on Windows or with a package, set `bind = "127.0.0.1:8080"` under `[http]` in `server.toml` before you update
- After a move to 7080, the page of a web update cannot reconnect. Open Gameweaver on port 7080
- Point your reverse proxy, firewall rules, bookmarks and `http.public_url` at port 7080
- Docker: change `"127.0.0.1:8080:8080"` to `"127.0.0.1:8080:7080"` to keep the address you use now. If `server.toml` has `trusted_proxies` and no reverse proxy is in front, remove that line, see [plain HTTP](install-server-docker.md#plain-http)

## Version 0.3.0 and Linux hosts

The service file of Woven 0.2.0 and older stops Woven on Linux from installing and starting games. Update Woven first. How the host gets the new service file depends on how Woven was installed:

- `.deb` or `.rpm` package: installing the new package replaces it
- Archive (`.tar.gz`): an update from the web UI does not replace it. Run the installer of the new version on the host once, see [install Woven](install-woven.md)

If you cannot run the installer, [allow the blocked calls by hand](troubleshooting.md#every-install-fails-on-a-linux-host).

## Version 0.3.0 refuses some environment variables

A game definition can no longer set variables that choose another .NET or load code into the game: `DOTNET_ROOT` and names that start with it, `DOTNET_STARTUP_HOOKS`, `DOTNET_ADDITIONAL_DEPS`, `DOTNET_SHARED_STORE`, `DOTNET_SERVICING`, `DOTNET_GCName`, `DOTNET_GCPath` (also with `COMPlus_`), and names that start with `CORECLR_` or `COR_`. The games of the built-in catalog do not use them.

A server that uses one keeps running after the update, but it does not start again. Admins get the notification **Game servers cannot start** with the servers and the variable. To correct a server:

1. Remove the variable from the profile that sets it: the default profile of the game, the shared profile or the server's own changes
2. If the game needs another .NET, set `dotnet` under `[runtime.interpreters]` in the `woven.toml` of the host, see [install Woven](install-woven.md)

## Version 0.3.0 and shared catalogs

When other Gameweaver servers [follow your catalog](games.md#follow-an-upstream-catalog), update them first. Version 0.2.0 refuses every game that has a license agreement; it keeps what it has of such a game.

## Several server processes on one database

When several Gameweaver server processes use the same PostgreSQL database, stop all of them before the update and start them again with the new version.

## Update the server from the web UI

You need the `system.update` permission. Admins have it.

1. Open **Admin > Updates**
2. Choose **Check now**, or wait for the check that runs every 12 hours
3. Read the release notes, then choose **Apply**
4. Wait while the page follows the update. It reconnects by itself when the server restarts
5. The update is done when the page shows **Confirmed**

The progress stays open after the update ends, with the result and the log, until you close it.

![Updates page offering a newer release](../images/screenshots/admin-updates.png)

**Rolled back** means the new version did not start properly. The previous version runs again and the page shows the reason.

During an update you can read pages but cannot change anything.

| Installed with | Update from the web page |
| --- | --- |
| Linux tarball, `.deb`, `.rpm` | Yes. Needs polkit |
| Windows zip or setup program | Yes |
| Docker | No, see [upgrade a Docker install](#upgrade-a-docker-install) |
| Built from source or copied by hand | No. Update it the way you installed it |

## Upgrade a Docker install

1. Read the release notes and [back up the database](backup-and-recovery.md#back-up-with-docker)
2. Set the new version in the `.env` file next to the compose file:

   ```text
   GAMEWEAVER_VERSION=<X.Y.Z>
   ```

3. Pull the image:

   ```bash
   docker compose pull
   ```

4. Start it:

   ```bash
   docker compose up -d
   ```

If your compose file names the image directly, change that line to `ghcr.io/rwobig93/gameweaver:<X.Y.Z>`.

A container does not roll back by itself. To go back, [restore your backup](backup-and-recovery.md#restore-with-docker) and start the previous version.

Then [update your hosts](#woven-updates-for-hosts).

## Roll back an update

After a confirmed update, choose **Rollback** on **Admin > Updates**.

- Within 7 days, this also restores the database from before the update. Changes made since then are undone, except the audit log
- After 7 days, you can roll back only the program, and only if the update did not change the database. Otherwise [restore a backup](backup-and-recovery.md)

With PostgreSQL, a rollback that restores the database needs the [PostgreSQL client tools](#postgresql-client-tools). When they are missing or do not fit, the page shows the reason in place of **Rollback** and nothing is stopped. Fix it, then reload the page

After a database restore, everyone is signed out. The page lists the account and permission changes that were undone, so you can make them again.

A failed update rolls back by itself.

## Automatic install

Turn on `updates.auto_install` to install new releases without an admin. It never installs a version that failed on this server before. On PostgreSQL it installs only when it can save the database first.

## PostgreSQL client tools

SQLite needs nothing extra. On PostgreSQL, an update saves the database first and needs `pg_dump` and `pg_restore` of the same major version as the database server. A restore needs them too.

Newer tools work only when the server is PostgreSQL 17 or newer: tools of version 17 and newer cannot restore into a server of version 16 or older. Tools older than the server never work.

1. Install the tools, for example the `postgresql-client-<version>` package, where `<version>` is the major version of your database server
2. Set `updates.pg_bin_dir` in the settings file to their folder when they are not found, or when several versions are installed. Debian and Ubuntu then run the newest `pg_dump` by default, so name the folder of the right one, for example `/usr/lib/postgresql/<version>/bin`. Only root (Administrators on Windows) may be able to write to it
3. Make sure the database role owns Gameweaver's schema and can create schemas

When you change the PostgreSQL version of the server, see [Move to a newer PostgreSQL version](upgrade-postgresql.md) for the order of tools and server.

To update without saving the database, tick **I understand a rollback will not restore the database**. This is recorded in the audit log.

## Where updates come from

Releases are on [GitHub](https://github.com/rwobig93/Gameweaver/releases) and [GitLab](https://gitlab.wobig.tech/applications/gameweaver/-/releases).

The server asks GitHub first. It asks GitLab only when GitHub gives no usable answer: no connection, a timeout, a broken download, an HTTP error, or a certificate the server does not trust. A release that fails a check is refused, and GitLab is not asked. You get a notification.

Version 0.1.0 asks GitLab only, until you update it.

### Use another address

Set `updates.manifest_url` in **Admin > Settings**. The server then asks only that address. The release must still carry a valid Gameweaver signature. An update never changes an address you set. Choose **Restore default** to go back.

The GitLab address is:

```text
https://gitlab.wobig.tech/api/v4/projects/111/packages/generic/gameweaver-latest/stable/manifest.json
```

Use it when a DNS filter answers for GitHub with a private or `0.0.0.0` address. See [updates are not found](troubleshooting.md#updates-are-not-found-or-do-not-download). The download of an update comes from the same place as the release information.

### What the update check contacts

The check downloads the release information and its signature over HTTPS. It sends nothing about your server. Turn it off with `updates.check_enabled`.

## Woven updates for hosts

The server carries the Woven installers of its own version. By default hosts update to that version, so they need no internet access.

`updates.woven_source` chooses the version:

| Value | Hosts get |
| --- | --- |
| `server` (default) | The Woven that comes with this server |
| `release` | The latest release. Needs `updates.check_enabled` |

The setting also decides which tab **Hosts > Add host** shows first. The install commands there always install the server's own version, see [install Woven](install-woven.md#install-woven-with-one-command).

A host is never downgraded. A host whose Woven was not installed by an installer cannot update itself.

### Update Woven on a host

1. Open the host's page and choose **Update Woven to** the shown version. You need `host.manage`
2. Read the confirmation, then confirm

Game servers keep running. Woven waits up to 15 minutes for running installs, updates and backups. If they are still running, the update fails with `busy` and nothing changes.

To update several hosts, use **Update Woven** on the hosts list. Keep the page open. A failed group stops the next ones.

### Where the bundle lives

| Server installed with | Folder with the Woven installers |
| --- | --- |
| Linux tarball | `/opt/gameweaver/share/woven-bundle/` |
| `.deb`, `.rpm` or Docker | `/usr/share/gameweaver/woven-bundle/` |
| Windows | `%ProgramFiles%\Gameweaver\Server\woven-bundle\` |
| Anything else | None, unless `updates.woven_bundle_dir` is set |

The server checks these files when it starts. **Admin > Updates** shows the result under **Woven for hosts**.

### Release fallback

Turn on `updates.woven_release_fallback` to offer the latest release to hosts that the server's own Woven cannot serve. It is off by default and needs `updates.check_enabled`. The latest release can be newer than your server.

### Automatic Woven updates

Turn on `updates.woven_auto_update` to update hosts after a confirmed server update. It works only with `updates.woven_source` set to `server`.

- It starts 30 minutes after the server update, so you can roll back first
- It updates one host, then up to 5 at a time
- A failed update pauses the rollout. Choose **Resume** or **Cancel** under **Automatic Woven updates** on **Admin > Updates**

### What a Woven rollback restores

If the new Woven is not healthy within 6 minutes, the previous Woven and its settings come back. Running game servers are not touched. The host's page shows the reason, and that version is marked as failed for the host.

## Keep the installed package for rollbacks

Only `.deb`, `.rpm` and Windows setup installs need this. They roll back by installing the previous package again, so a copy must be kept. Updates from the web page keep it for you. Keep it yourself after you install or upgrade a package by hand.

Put `SHA256SUMS` and `SHA256SUMS.minisig2` of that release next to the package. On Linux:

```bash
sudo /usr/libexec/gameweaver/gw-update-helper seed-package --component woven --package ./gameweaver-woven-<X.Y.Z>-amd64.deb --sums ./SHA256SUMS
```

On Windows, in an elevated PowerShell, with `<version>` the newest folder under `UpdateHelper\bin`:

```powershell
& "$env:ProgramFiles\Gameweaver\Woven\UpdateHelper\bin\<version>\gw-update-helper.exe" seed-package --component woven --package .\gameweaver-woven-<X.Y.Z>-x86_64-setup.exe --sums .\SHA256SUMS
```

For the server, use `--component server`, the server package and the `Server` folder. Development builds have no signed `SHA256SUMS`, so their packages cannot be kept.

## Back up and restore the database

See [back up and recover Gameweaver](backup-and-recovery.md).

## Recover from an interrupted update

After a power cut or a stopped update, start the update helper again. It finishes the update or puts the previous version back.

Linux, for the server:

```bash
sudo systemctl start gameweaver-update@server.service
```

For Woven:

```bash
sudo systemctl start gameweaver-update@woven.service
```

Windows, in an elevated PowerShell, for the server:

```powershell
sc.exe start GameweaverUpdateServer
```

For Woven:

```powershell
sc.exe start GameweaverUpdateWoven
```

To see what happened, run `sudo journalctl -u gameweaver-update@server.service -n 50` on Linux. On Windows read `helper.log` in `%ProgramData%\Gameweaver\UpdateHelper\server` or `woven`.

## Troubleshooting

| Symptom | Fix |
| --- | --- |
| The update check fails or an update cannot download | See [updates are not found](troubleshooting.md#updates-are-not-found-or-do-not-download) |
| The update was refused and nothing changed | Read the reason in `helper.log`, then download the release again |
| The update was refused because the installed package is not in the update helper's cache | [Keep the installed package](#keep-the-installed-package-for-rollbacks), then update again |
| The update was rolled back | Read the server log of the new version. Automatic updates skip that version |
| Apply or rollback says `pg_tools_missing` or `pg_restore_not_permitted` | See [PostgreSQL client tools](#postgresql-client-tools) |
| The log says restoring the database snapshot failed | Start the server again, it retries. If it still fails, rename the schema `<schema>_pre_restore_<time>` back to `<schema>` as the database owner |
| Apply or restore says `database.pg_schema` is `public` | Move Gameweaver to its own schema (the default is `gameweaver`) |
| Apply says the version failed on this server before | Read the earlier reason on the page, then confirm to try again |
| The server stays in maintenance after a restart | Wait, or [start the update helper](#recover-from-an-interrupted-update) |
| The update failed and Woven is stopped | Read the helper and Woven logs, fix the cause, then start Woven |
| **Woven for hosts** shows the bundle as missing or invalid | Reinstall the server package |
| Hosts are offered a Woven newer than the server | Turn `updates.woven_release_fallback` off |

Back to the [user guide](README.md).
