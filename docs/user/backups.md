# Backups

Audience: people who run game servers

A backup is an archive of a game server's saves and settings, kept on the server's host. To back up Gameweaver itself, see [back up and recover Gameweaver](backup-and-recovery.md)

The **Backups** tab of a server needs `server.backup` on that server

## Back up now

1. Open the server's **Backups** tab
2. Choose **Back up now**
3. Add a note if you like, then choose **Start backup**

The backup shows as pending until the host has written it. Manual backups are never deleted automatically

![Backups tab with five backups and a schedule](../images/screenshots/user-backups.png)

## Set a backup schedule

1. On the **Backups** tab, find **Schedule**
2. Enter **Schedule (cron)**, for example `0 4 * * *` for 04:00 every day. Leave it empty for none
3. Set **Scheduled backups to keep** (1 to 1000, default 7)
4. Turn on **Back up before every update** if you want
5. Choose **Save schedule**

Only scheduled backups are deleted when there are more than you keep. For several times a day in another time zone, add a [scheduled task](schedules.md)

## Restore a backup

1. On the **Backups** tab, choose **Restore** on the backup
2. Confirm

The server stops, the saved files are put back, and it starts again if it should be running. Files that were not in the backup are removed from the backed-up folders. A file or folder the backup does not hold at all stays as it is. A damaged archive changes nothing (`backup_corrupt`)

Restored files get back the time of their last change, also from backups you made earlier. A game that loads its newest save loads the one that was the newest at the time of the backup

To restore into another server, use the [API](#api). It must be installed, run the same game and be on the same host

## Download or delete

- **Download** saves a `.tar.zst` archive. The host must be online. Unpack it with `tar --zstd -xf backup.tar.zst`
- **Delete** removes the archive from the host

Backups can contain passwords from the game's settings, so keep downloads safe. Downloads are recorded in the [audit log](audit.md)

## Keep a copy elsewhere

Backups are on the same machine as the server, so a broken disk takes both. Download important ones, or copy the host's backup folder with your own tool:

| Host | Folder |
| --- | --- |
| Linux | `/var/lib/gameweaver-woven/backups` |
| Windows | `%ProgramData%\Gameweaver\Woven\backups` |

Gameweaver cannot copy backups to S3 or a file share

## Backups of deleted servers

Deleting a server keeps its backups unless you tick the box. Afterward only the person who owned the server at the time of the backup, and admins, can see them

## What a backup holds

- The game's saves and configuration files
- Links and files owned by other accounts are skipped and listed with the backup
- Files that Windows Server deduplicated are skipped too. The owner and the watchers of the server then get the notification that the backup is incomplete. Do not restore such a backup while the files are still on the host: a restore replaces whole folders, which deletes the files the backup lacks. To fix it, see [files are deduplicated by Windows](troubleshooting.md#files-are-deduplicated-by-windows)
- When a save command does not reach the running game, the backup says so. It may then lack the latest changes. Back up again when the console of the server works
- A game without any of these cannot be backed up (`backup_nothing_included`)

While a server [needs an update](profiles.md#when-a-server-needs-an-update), the backup takes the files from where they are now, not from the new paths

A game definition can choose what is included and pause saving during the backup. See [game definitions](../dev/game-definitions.md)

## API

| What | Route |
| --- | --- |
| Back up | `POST /api/v1/servers/<id>/backups` with an optional `{"note": "..."}` |
| List | `GET /api/v1/servers/<id>/backups`, `GET /api/v1/backups` (includes deleted servers), `GET /api/v1/backups/<id>` |
| Schedule | `GET` and `PUT /api/v1/servers/<id>/backup-settings`: `cron`, `keep_last`, `pre_update` |
| Restore | `POST /api/v1/backups/<id>/restore` with `{"target_server_id": "<server>"}`; needs `server.backup` on both servers |
| Download | `GET /api/v1/backups/<id>/download` |
| Delete | `DELETE /api/v1/backups/<id>` |

The `cron` time zone is the setting `jobs.timezone`

Back to the [user guide](README.md)
