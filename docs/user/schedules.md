# Scheduled tasks

Audience: people who run game servers

A server can restart, update, back up, run a command or delete old log files on a schedule, and warn players first

## Add a task

1. Open the server's **Schedules** tab
2. Choose **New schedule**
3. Enter a **Name** and pick an **Action**
4. Pick one of the **Ready-made schedules**, or set the **Schedule type** and time
5. Check the **Time zone** and the list of next runs
6. Choose **Save**

You need the permission of the action you pick. The task runs with your permissions and is disabled if you lose them

## Choose an action

| Action | What it needs | Permission |
| --- | --- | --- |
| Restart | Nothing | `server.start` and `server.stop` |
| Console command | **Console line** | `server.console.write` |
| RCON command | **RCON command** | `server.console.write` |
| Backup | Nothing | `server.backup` |
| Update | Whether to verify the game files | `server.edit` |
| Cleanup | **Log directory**, **File names to delete**, **Older than (days)** | `server.files.write` |

Cleanup deletes only files directly inside the game's log directory that match your patterns, such as `*.log`

## Warn players

1. Set **Warn players (minutes ahead)**. 0 sends no warning
2. Pick **Warn through**: console or RCON
3. Enter the **Warning text**, for example `say Restarting in {minutes} minutes`

`{minutes}`, `{seconds}` and `{action}` are filled in

## Manage tasks

Each row has an **Enabled** switch and the buttons **Runs** (history), **Run now**, **Edit** and **Delete**

## Good to know

- A task starts up to a minute after its time
- Restarts, backups, updates and cleanups run at most every 15 minutes, commands at most every minute
- A server has at most 20 tasks
- A run is skipped while an earlier one is still waiting
- If a run is more than five minutes late, **If the run was missed** decides: skip it, or run it once
- Do not put passwords in commands. They are stored and shown as typed
- A restart or update never makes a new world. When the save of a [game that needs one](game-servers.md#first-start-of-a-game-that-needs-a-save) is missing, the run fails and the server keeps running

To back up on a simple schedule with automatic cleanup, use the [backup schedule](backups.md#set-a-backup-schedule) instead

## API

| What | Route |
| --- | --- |
| List, read, history | `GET /api/v1/servers/<id>/schedules`, `.../schedules/<schedule>`, `.../schedules/<schedule>/runs` |
| Preview next runs | `POST /api/v1/servers/<id>/schedule-preview` with `kind`, `schedule`, `tz` |
| Create, replace, delete | `POST /api/v1/servers/<id>/schedules`, `PUT` and `DELETE` on `.../schedules/<schedule>` |
| Run now | `POST .../schedules/<schedule>/run` |

`kind` is `cron` (five fields) or `daily_at` (`HH:MM`). `tz` is a name such as `Europe/Berlin`. `missed_policy` is `skip` or `run_once`. `warn_before_secs` is 0 to 3600

Back to the [user guide](README.md)
