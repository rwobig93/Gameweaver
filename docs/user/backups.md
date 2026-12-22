# Backups

Audience: people who install and run Gameweaver

A backup is an archive of a game server's save, config and backup files, written by Woven on the server's host. Backups can be taken on demand, on a schedule and before every update, downloaded, restored into the same or another server, and they stay after their server is deleted

## What a backup holds

- By default: every resource of the game definition of kind `save_data`, `save_path_root`, `backup_path`, `config_file` and `config_path_root`
- A game definition can name the resources itself with a `backup` section, leave paths out with `exclude_globs` (`*` and `?` within one path segment, `**` across segments, a pattern without `/` matches a file name anywhere) and pause the game's saves with `quiesce` commands:

```json
"backup": {
  "include": ["world", "server_properties"],
  "exclude_globs": ["session.lock", "logs/**"],
  "quiesce": { "before": ["save-off", "save-all flush"], "after": ["save-on"], "wait_secs": 5 }
}
```

- `quiesce` commands are sent to the console of a running server (or to its RCON port with `"via": "rcon"`, using the server's RCON password) in order before the archive is written, then Woven waits `wait_secs`; the `after` commands are always sent once a `before` command went out, also when the backup failed
- Woven reads the server directory without following links. Links, files with more than one hard link and files owned by another account than the game or Woven account are left out and listed with the backup (`skipped`, with a reason such as `hard_linked`), so a game or mod cannot make Woven copy files it cannot read itself
- A game definition that names no such paths cannot be backed up (`409` `backup_nothing_included`)

## In the web interface

Open a server and choose the **Backups** tab. The tab appears for accounts with `server.backup` on the server.

![Server backups tab](../images/screenshots/server-backups.png)

- **Back up now** asks for an optional note and starts a manual backup
- The table lists the server's backups with their status. **Download**, **Restore** and **Delete** act on a backup; restore and delete ask for confirmation. The web interface restores a backup into the server it belongs to; restoring into another server needs the API
- **Schedule** holds the cron expression, how many scheduled backups to keep and the switch **Back up before every update**. Save them with **Save schedule**

## Take a backup

`POST /api/v1/servers/<id>/backups` with an optional `{"note": "before the big build"}` (up to 512 characters). You need `server.backup` on the server. The answer is `202` with the backup in status `pending`; it becomes `ready` with its size and SHA-256 once the host wrote it, or `failed` with an `error`

`GET /api/v1/servers/<id>/backups` lists a server's backups, newest first. `GET /api/v1/backups` lists every backup you may access, including backups of servers that were deleted, and `GET /api/v1/backups/<id>` reads one

## Schedules and retention

`GET` and `PUT /api/v1/servers/<id>/backup-settings` read and change a server's settings:

| Field | Meaning | Default |
| --- | --- | --- |
| `cron` | Five-field cron expression (`0 4 * * *` is every day at 04:00) in the server's job time zone (`jobs.timezone`); `null` or empty for no scheduled backups | none |
| `keep_last` | Scheduled backups kept, 1 to 1000; older scheduled backups are deleted | 7 |
| `pre_update` | Take a backup before every update | `false` |

- The `backups.schedule` job checks every minute for schedules that are due; see the jobs page for its runs
- Retention only deletes scheduled backups. Manual and pre-update backups stay until you delete them
- With `pre_update` on, an update queues the backup first, so the host writes it before the update runs
- A `backup` [scheduled task](game-servers.md#scheduled-tasks) takes a scheduled backup too, with its own cron or daily time and time zone; it counts for the same `keep_last` retention

## Restore

`POST /api/v1/backups/<id>/restore` with `{"target_server_id": "<server>"}`

- You need `server.backup` on the server the backup was taken of and on the target server
- The target must be on the same host and run the same game, and it must be installed
- Woven first checks the archive against its recorded SHA-256 and unpacks it; a damaged archive fails here and nothing changes (`backup_corrupt`)
- Then the server is stopped, every backed-up path is replaced by its archived copy (a path the backup did not contain is removed), the files are handed back to the game account, and the server starts again when its desired state is running
- The answer is `202` with the `activity_id` of the restore; follow it under [activity](activity.md)

## Download

`GET /api/v1/backups/<id>/download` streams the archive (`.tar.zst`: a tar archive compressed with zstd) through the Gameweaver server. The host must be online. Backups can hold passwords from the game's configuration; downloads are audited

To unpack a download: `zstd -d backup.tar.zst` and `tar -xf backup.tar`, or `tar --zstd -xf backup.tar.zst` with GNU tar

## Delete

`DELETE /api/v1/backups/<id>` asks the host to delete the archive; the backup disappears once it did (`202`). Deleting a server keeps its backups unless you pass `delete_backups=true`

## Backups of deleted servers

When a server is deleted, its backups stay. Only the server's owner at the time of each backup and Admins can see, download, restore and delete them; everyone else, also people who held permissions on the deleted server, gets `404`

## Where the files live

- On the host, in `backups_root` of the Woven configuration (`/var/lib/gameweaver-woven/backups` on Linux, `%ProgramData%\Gameweaver\Woven\backups` on Windows), as `<server id>/<backup id>.tar.zst`
- The directory belongs to the Woven account; the game account cannot read or change it
- Backups run in a separate low-priority process (lower CPU and IO priority), so a running game keeps its share of the machine

## Off-host copies

Backups live on the same machine as the server, so a disk failure or a lost host takes them along. Copy them elsewhere regularly: download important backups, or copy `backups_root` with your usual backup tool. Copies to S3 or SMB from Gameweaver itself are not available yet
