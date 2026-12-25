# Game servers

Audience: people who install and run Gameweaver

Each game server has a desired state: running or stopped. Starting or stopping a server sets it, and Woven on the host keeps the server in that state on its own, also while the host cannot reach the Gameweaver server

All game servers on a host share one trust boundary with the host owner, so a hostile mod in one server can read and change the files of the others. See [game servers on one host share trust](security.md#game-servers-on-one-host-share-trust)

## Create a server

In the web interface, use the create wizard described in [first-game-server](first-game-server.md). To create a server through the API, send `POST /api/v1/servers` with a `name` (1 to 64 characters), the `host_id`, the `game_id` and, optionally, a `shared_profile_id`, `is_private`, `eula_accepted` and the passwords `password`, `admin_password` and `rcon_password`

- You need `server.create` on the host, or `server.create` and `host.view` everywhere. The Operator role has both
- The game must run on the host's operating system, and the host must have connected at least once so its operating system is known
- You become the owner and get the Admin level on the new server
- An RCON password is generated when you do not set one
- For a manual game, the game needs a current file, and a game with a licence (such as the Minecraft EULA) needs `eula_accepted: true`; otherwise the answer is `409` with `no_game_file` or `acceptance_required` and nothing is created
- The answer is `202` with the server and the `activity_id` of its install. Follow the install under [activity](activity.md)
- Send an `Idempotency-Key` header (1 to 128 visible ASCII characters) to make a retried request safe. For 10 minutes, a repeat from the same account with the same key and the same request returns the first `202` and creates nothing. The same key with a different server name, host, game, profile, privacy or licence flag is refused with `422` `idempotency_key_reused`. The passwords are not part of that comparison
- `GET /api/v1/servers/create-options?game_id=<id>&host_id=<id>` lists the hosts you can see with whether the game can be created there and why not, the ports the server would get, the acceptances the game requires and the settings its definition uses. The create wizard reads it. See [first-game-server](first-game-server.md)

## Actions

Each action answers `202` with the `activity_id` of the activity that carries it out

| Action | Route | Permission | Desired state afterwards |
| --- | --- | --- | --- |
| Install the game files | `POST /api/v1/servers/<id>/install` | `server.edit` | Unchanged |
| Update the game files (`?validate=true` also checks existing files) | `POST /api/v1/servers/<id>/update` | `server.edit` | Unchanged |
| Roll back the last update of a manual game | `POST /api/v1/servers/<id>/rollback` | `server.edit` | Unchanged |
| Start | `POST /api/v1/servers/<id>/start` | `server.start` | Running |
| Stop gracefully | `POST /api/v1/servers/<id>/stop` | `server.stop` | Stopped |
| Restart | `POST /api/v1/servers/<id>/restart` | `server.start` and `server.stop` | Running |
| Kill at once | `POST /api/v1/servers/<id>/kill` | `server.stop` | Stopped |

A kill cannot be cancelled once it is queued, not even by someone who may stop the server: cancelling it answers `409`. Other actions can be cancelled from the activity list

Before a start or restart of an installed server, and after you change its override or shared profile, Gameweaver sends the host the configuration files with your settings filled in (name, ports, passwords, licence acceptance). Settings that have no value yet are not written

A server left running is started again after its host reboots, because running is its desired state. Stopping or killing it is what keeps it down

## Servers that need setup

When the game's default profile has no start-up step for the host's operating system, the install still runs but the server cannot start. After the install, the host scans the server directory and reports suggested executables and configuration files; someone with `game.manage` reviews them on the game's default profile page ([install discovery](profiles.md#install-discovery)). The game's discovery overview (`GET /api/v1/games/{id}/discovery`) lists the operating systems that still need a start-up step in `launch_missing_for`

## Settings and passwords

- `GET /api/v1/servers/<id>` returns the server with its version in the `ETag` header. Passwords are never returned, only whether each is set (`password_set`, `admin_password_set`, `rcon_password_set`)
- `PATCH /api/v1/servers/<id>` changes the `name`, the `shared_profile_id` (`null` removes it), the server's own `override`, `is_private`, `eula_accepted` and the limits `max_players`, `memory_min_mb` and `memory_max_mb` (`null` clears one). Send the version you read as an `If-Match` header or as `expected_version`. If someone changed the server since, the answer is `412` with code `version_conflict` and the current server; without a version it is `428`. Needs `server.edit`
- `PUT /api/v1/servers/<id>/secrets/<kind>` with `{"value": "..."}` sets the `password`, `admin_password` or `rcon_password`; `{"value": null}` clears it. A password has 1 to 128 characters, no control characters, and does not start with `-` or `@`. It is encrypted at rest and never shown again. Needs `server.edit`
- `GET /api/v1/servers/<id>/effective-config` shows the configuration the server runs with: the game default, its shared profile and its override, with the layer each value came from (see [profiles](profiles.md)). Passwords appear only as placeholders such as `{{gw.password}}`

## Player and memory limits

- `max_players` (1 to 100000), `memory_min_mb` and `memory_max_mb` (64 to 1048576 megabytes, minimum not above maximum) are set when you create a server and changed with `PATCH`. Memory is passed to the game as a heap size such as `2048M`. A maximum above the memory the host reported is refused
- A game needs a limit only when its definition uses it (`{{gw.max_players}}`, `{{gw.memory_min}}` or `{{gw.memory_max}}`). Creating a server without a limit its game uses fails with `400` naming the missing fields, and a limit the game needs cannot be cleared
- Changing a limit sends the host the new launch values at once. If a host start reports that the launch values have not arrived, the host has not heard from Gameweaver since the server was set up: start again once the host is connected

## Ports and firewall

- Every host has port ranges (`PATCH /api/v1/hosts/<id>` with `port_ranges`, such as `27015-27050,7777`). Ports below 1024 are not allowed. A new server gets the lowest free ports of its host's ranges, and ports that belong together, such as a query port one above the game port, are kept together. A host without port ranges gives its servers no ports until ranges are set
- A port is held by one server per host and protocol. A game that needs TCP and UDP on one number holds both. If no free ports are left, creating a server fails with `409 ports_exhausted`
- `PATCH /api/v1/servers/<id>/ports` with `{"ports": {"game": 27020}, "expected_version": 3}` moves a server to other ports; roles you leave out keep theirs, and roles fixed to another (query = game + 1) follow it. A port outside the ranges, below 1024, or for a role the game does not have is `400`; a port another server holds is `409 port_in_use`; a stale version is `412`. An installed server gets the new configuration at once and uses it after its next restart. Needs `server.edit`
- Before a start, Woven checks that the server's ports are free on the host. If another program holds one, the start fails with `port_in_use` and the server stays stopped
- `POST /api/v1/servers/<id>/reachability` asks the host which ports are in use for the server, flags ports that differ from the allocated ones, and lists the firewall commands for the host's operating system (`netsh` on Windows, `ufw` and `firewall-cmd` on Linux). Run them yourself with administrator rights; Gameweaver never changes a firewall. Needs `server.edit`
- With the setting `ports.reachability_probe` on, the same call also probes the host's own public addresses from the server: a TCP connect for TCP ports, and a query for UDP query ports. Other UDP ports are reported as `unverified`. Only addresses the host reported for itself are probed, and a server is probed at most once every ten seconds

## Console and RCON

Woven captures what the game writes to its console and sends it to the Gameweaver server, which keeps the last 2,000 lines of each server in memory

| What | Route | Permission |
| --- | --- | --- |
| Read recent output | `GET /api/v1/servers/<id>/console?since_seq=<n>` | `server.console.read` |
| Live output | WebSocket topic `console:<id>` | `server.console.read` |
| Send a line to the console input | `POST /api/v1/servers/<id>/console` with `{"line": "..."}` | `server.console.write` |
| A launch step's console | add `?step=<key>` to the read, `"step": "<key>"` to the input; topic `console:<id>:<key>` | the same |
| Run an RCON command | `POST /api/v1/servers/<id>/rcon` with `{"command": "..."}` | `server.console.write` |

Every server level except View includes reading the console; only Edit and Admin (owners hold Admin) include writing to it

- Lines are numbered and the numbers keep growing across restarts of the game. `since_seq` returns only the lines after that number; `truncated: true` means some of them were already dropped from memory. Subscribe to the topic with the returned `topic_seq` and `epoch` to continue without a hole
- Output is untrusted text from the game. Control characters, terminal escape sequences other than colours and bidirectional overrides are removed, and a line is cut at 4 KiB
- Lines lost on the way, for example when the host could not keep up with a burst, show up as gaps with the number of lost lines when it is known. Lines written while Woven was stopped are delivered when it starts again, as long as the game kept running
- Console input and RCON commands are one line of at most 1 KiB without line breaks or control characters (`400` otherwise). The server must be running on a connected host (`409` with `server_not_running` or `host_offline`). Console input answers `202` with the `activity_id` that carries it to the host
- RCON waits for the game's reply and answers `200` with the `output` (at most 64 KiB, `truncated` when cut). Woven connects to the server's RCON port on the host's own loopback interface with its RCON password, so the game needs RCON enabled on that port. Failures answer `502` with a code such as `rcon_auth_failed`, `rcon_unreachable` or `rcon_not_configured`; no reply within 20 seconds answers `504` with `rcon_timeout`
- A game with several launch steps has one console per step. Without `step`, or with the primary step's key, you get the game's console; a key the server does not run answers `404`
- Every console line and RCON command is recorded in the [audit log](audit.md) with the actor. Values that look like passwords or tokens, such as the word after `password` or the value of `token=...`, are replaced with `[redacted]`. Other text is recorded as typed, so do not type secrets into the console that do not follow those patterns

### Console tips in the web interface

- The output follows the newest line; scroll up to pause it and use "Jump to latest" to follow again
- Search highlights matches, "Matches only" hides other lines, and "Download visible" saves what is shown as a text file
- The console keeps the last 10,000 lines in your browser; the full log is under Logs
- In the command field Enter sends, Up and Down step through the commands you sent in this session, and Escape moves focus to the output
- The RCON switch appears when the game has RCON set up; with it on, commands go through RCON and the reply is shown in the console
- The field is disabled with a reason when the server is stopped or you lack the console write permission

## Scheduled tasks

A server can run tasks on a schedule: restart it, send a console line or an RCON command, take a backup, update it or delete old log files. Each task can warn players in the game first

In the web interface, open the server's **Schedules** tab. **New schedule** opens a form with the name, the action and its parameters, a ready-made or custom cadence (cron or a daily time), the time zone, the player warning, what to do with a missed run and the **Enabled** switch; the form lists the next runs before you save. Each row has an Enabled switch, **Run now**, the run history, **Edit** and **Delete**. The routes below do the same

| What | Route | Permission |
| --- | --- | --- |
| List, read, run history | `GET /api/v1/servers/<id>/schedules`, `.../schedules/<schedule>`, `.../schedules/<schedule>/runs` | `server.view` |
| Next runs of a cadence | `POST /api/v1/servers/<id>/schedule-preview` with `kind`, `schedule`, `tz` | `server.view` |
| Create, replace, delete | `POST /api/v1/servers/<id>/schedules`, `PUT` and `DELETE` on `.../schedules/<schedule>` | the permissions of the action |
| Run now | `POST .../schedules/<schedule>/run` (answers `202`; `409` `schedule_busy` while another run of the server is active) | the permissions of the action |

| Action | `params` | Needs |
| --- | --- | --- |
| `restart` | none; restarts the whole server, all launch steps | `server.start` and `server.stop` |
| `command` | `{"line": "save-all"}` sent to the console input | `server.console.write` |
| `rcon` | `{"command": "list"}` sent over RCON | `server.console.write` |
| `backup` | none; a scheduled backup, kept by the server's backup retention | `server.backup` |
| `update` | `{"validate": false}`; a pre-update backup is taken when the server's backup settings ask for one | `server.edit` |
| `cleanup` | `{"root": "logs", "globs": ["*.log"], "older_than_days": 14}` | `server.files.write` |

- A schedule is `kind` `cron` (five fields such as `0 4 * * 1`) or `daily_at` (`HH:MM`), evaluated in the IANA zone `tz` (for example `Europe/Berlin`; the server's `jobs.timezone` when omitted, and stored with the schedule). A daily time follows the clock across daylight saving changes: it runs once a day, a time skipped by the change runs right after the gap, and a time that occurs twice runs at its first occurrence
- Restarts, backups, updates and cleanups run at most every 15 minutes, commands at most every minute. A server has at most 20 schedules
- The dispatcher job `server_schedules.dispatch` checks every minute, so a task starts up to a minute after its time. It only ever has one scheduled run per server at a time: a run that comes due while an earlier one is still waiting for its activity is recorded as `skipped`
- `missed_policy` decides what happens to a run that came due more than five minutes late, for example while the Gameweaver server was down: `skip` (default) records it as `missed` and waits for the next time, `run_once` runs it once now however many runs were missed
- `warn_before_secs` (0 to 3600) with `warn_command_template` sends a one-line text through `warn_via` (`console`, the default, or `rcon`) that long before the run, if the server is running on a connected host. `{minutes}` (rounded up), `{seconds}` and `{action}` in the template are replaced, for example `say Restarting in {minutes} minutes`. The text is checked like console input: one line of at most 1 KiB without control characters
- The `cleanup` action lists the log directory of the game definition named by `root` (a `log_path_root` resource key, never a path you type) and deletes regular files directly inside it that match one of the globs (`*` and `?` only) and were last modified more than `older_than_days` ago, at most 500 per run. Directories, links and files of unknown age stay. The host's file manager rules apply to each deletion
- A schedule runs with the permissions of the account that last saved it (`run_as`; `created_by` stays the creator). The dispatcher checks every minute that the account still holds the permissions of the action and is enabled; if not, the schedule is disabled with a `disabled_reason`. Saving it again as an account that holds them enables it. Only callers who hold the action's permissions see its `params` and warning text
- The actions run as the system actor `schedule` and appear in the activity list. Creating, changing, deleting, disabling and every run are in the [audit log](audit.md) (`server.schedule.*`); a run's entry names the schedule, the creator, the account it runs as and the activity. Do not put passwords in parameters: they are stored and shown as typed
- The last 50 runs of each schedule are kept: when it was due, when it started, the outcome (`running`, `succeeded`, `failed`, `skipped`, `missed`) and a short message

Scheduled backups with a retention count stay under [backup settings](backups.md#schedules-and-retention); use a `backup` task when a server needs several backup times or a different time zone

## Metrics and logs

### Resource use

Woven reports the CPU use, memory, player count and, where it can, network use of every running server about every 15 seconds. The figures cover the server's whole process tree, so helper processes the game starts count too. The server keeps the latest sample for the live view and one-minute averages for 14 days (setting `metrics.server_retention_days`)

![Server metrics](../images/screenshots/server-metrics.png)

| What | Route | Permission |
| --- | --- | --- |
| History | `GET /api/v1/servers/<id>/metrics?range=5m\|1h\|24h\|7d` | `server.view` |
| Latest sample, live | WebSocket topic `server:<id>` (event `server_metrics`) | `server.view` |

- Points are averages of one minute for `5m` and `1h`, five minutes for `24h` and 30 minutes for `7d`. CPU is a percentage of one core, so a game using three cores shows about 300
- `players` is only present when the game's query protocol reports it. A server without a query protocol shows no players
- Network use per server is only measured on Linux hosts, from the systemd unit's IP accounting. On Windows hosts there is no simple per-process counter, so the network figures are left out and `network_available` is `false`. The count includes traffic on the loopback interface
- Processes that detach from their parent are not part of the tree and are not counted

### Logs

| What | Route | Permission |
| --- | --- | --- |
| List the logs | `GET /api/v1/servers/<id>/logs` | `server.files.read` or `server.console.read` |
| Download one log | `GET /api/v1/servers/<id>/logs/download?key=<key>` | `server.files.read` or `server.console.read` |
| Last lines of one log | `GET /api/v1/servers/<id>/logs/download?key=<key>&tail=<n>` | `server.files.read` or `server.console.read` |

- The list holds the captured console output (`console`, and `console.1` and so on for rolled files) and the logs the game definition names: its log files and the files directly inside its log directories. Keys come from the list. A key that is not in the list answers `404`, as does a caller who holds neither permission
- Sizes and the files of log directories are known while the host is connected; with the host offline the list still answers (`host_online: false`) without them, and a download needs the host (`409` `host_offline`)
- A download is an attachment (`Content-Disposition: attachment`, `X-Content-Type-Options: nosniff`) read through the host in chunks, up to 64 MiB. The host refuses files that are links, have more than one hard link or are not owned by the game account (`409` `log_untrusted`); a file that does not exist answers `404`. Each download is recorded in the [audit log](audit.md)
- `tail` returns the last `n` lines (1 to 256) as JSON instead of the file. Lines are untrusted game output with control characters removed

## File manager

Browse, edit, download and upload the files of a server. Everything stays inside the server's directory on its host: paths with `..`, absolute paths, drive letters, `:` streams and reserved names such as `CON` are refused (`400` `invalid_path`), and links are shown but never followed

| What | Route | Permission |
| --- | --- | --- |
| List a directory | `GET /api/v1/servers/<id>/files?path=<dir>` | `server.files.read` |
| Open a text file | `GET /api/v1/servers/<id>/files/content?path=<file>` | `server.files.read` |
| Save a text file | `PUT /api/v1/servers/<id>/files/content?path=<file>&expected_modified_at=<ms>` with `{"content": <text>}` | `server.files.write` |
| Get a transfer token | `POST /api/v1/servers/<id>/files/transfers` | `server.files.read` (download), `server.files.write` (upload) |
| Download a file | `GET /api/v1/servers/<id>/files/download?path=<file>&token=<token>` | `server.files.read` |
| Upload a file | `POST /api/v1/servers/<id>/files/upload?path=<file>&token=<token>&overwrite=<bool>` | `server.files.write` |
| Delete | `DELETE /api/v1/servers/<id>/files?path=<path>&recursive=<bool>` | `server.files.write` |
| Rename or move | `POST /api/v1/servers/<id>/files/rename` | `server.files.write` |
| New directory | `POST /api/v1/servers/<id>/files/mkdir` | `server.files.write` |
| Repair permissions | `POST /api/v1/servers/<id>/files/repair-permissions` | `server.files.write` |

- The editor opens UTF-8 text files up to 5 MiB. Files with a NUL byte in their first 8 KiB (`binary_file`) or that are not UTF-8 (`not_utf8`) answer `415`; download them instead
- A save sends back the `modified_at` the editor read. If the file changed since, the save is refused with `409` `stale_file` and nothing is written
- Downloads and uploads need a token from `POST .../files/transfers` with `{"path": ..., "direction": "download" | "upload"}`. A token works once, for 60 seconds, for you, that server, that path and that direction. Tokens are cancelled when your permissions change or the server is deleted
- Downloads are attachments (`application/octet-stream`, `X-Content-Type-Options: nosniff`). Uploads are `multipart/form-data` with one `file` field, limited by the `files.max_upload_bytes` setting; an existing file is only replaced with `overwrite=true`
- The host writes files atomically, as the game's account, and never marks an upload as executable
- The host refuses to read links, files with more than one hard link and files owned by an unexpected account (`422` `untrusted_file`)
- Changes are refused with `409` `server_busy` while an install, update, rollback, uninstall or restore is queued or running. The server must be installed and its host connected (`409` `host_offline`)
- Repair permissions gives every file back to the game's account with the expected permissions, for example after files were copied onto the host by hand
- Every save, upload, delete, rename, new directory, download and permission repair is recorded in the [audit log](audit.md) with its paths, never with file content

## Steam games and Steam accounts

Games that install through Steam are downloaded by SteamCMD on the host. Most dedicated servers download anonymously; some need a Steam account that owns the game

- Woven downloads SteamCMD from Valve the first time it needs it and remembers the download's fingerprint. If Valve's file changes, the host shows a warning; check it is a genuine SteamCMD release
- SteamCMD runs as its own account, `gameweaver-steam`, never as the game servers' account or Woven's. Its login data and the files with your Steam password are out of reach of game servers
- Before an install or update, a running server is stopped. An update with `?validate=true` checks every file and repairs what differs
- Woven needs free space on the disk of the servers folder: the game's size plus 10% when the size is known, otherwise 20 GB. Change the fallback with `[steamcmd] min_free_gb` in `woven.toml`
- A download cut short (for example a lost connection) is retried up to twice

### Steam accounts

Use a separate Steam account for game servers, not your personal one. A Steam account in Gameweaver belongs to the person who stored it

| What | Route | Who |
| --- | --- | --- |
| List your accounts (every account for an Admin) | `GET /api/v1/steam-accounts` | everyone signed in |
| Store an account | `POST /api/v1/steam-accounts` with `label`, `username`, `password` and `guard_mode` (`none`, `email` or `mobile`) | everyone signed in |
| Read one | `GET /api/v1/steam-accounts/<id>` | its owner or an Admin |
| Change the label, account name, password or guard mode | `PATCH /api/v1/steam-accounts/<id>` | its owner |
| Delete | `DELETE /api/v1/steam-accounts/<id>`; servers that used it download anonymously again | its owner or an Admin |
| Choose the account a server downloads with | `PUT /api/v1/servers/<id>/steam-account` with `{"steam_account_id": "<id>"}`, or `null` for anonymous | `server.edit` |
| See the server's account | `GET /api/v1/servers/<id>/steam-account` | `server.view` |

- The password is encrypted at rest and never shown again, not even to Admins. It has 1 to 128 characters without control characters or `"` (SteamCMD cannot take a password with `"`)
- Storing an account or changing it needs a browser sign-in, not an API token. If you have a second factor, you must have confirmed it in the last 10 minutes; otherwise the answer is `403` with code `mfa_stepup_required`
- A server can only use an account of the server's owner: choosing anyone else's answers `422` with `steam_account_forbidden`, and a game that does not install through Steam answers `422` with `not_steam`
- If the server changes owner later, its next install or update fails with `steam_account_forbidden` before the password is used. Choose an account of the new owner, or anonymous

### Steam Guard

With Steam Guard on the account, the install waits for a code and the activity shows `awaiting_steam_guard`. Send the code from the email or the Steam app with `POST /api/v1/activity/<id>/steam-guard` (see [Steam Guard codes](activity.md#steam-guard-codes)); only the person who started the install or the account's owner can send it. With a mobile authenticator you can also approve the login in the Steam app instead. SteamCMD remembers the login on the host, so later updates usually need no code

### When an install fails

| Code | What to do |
| --- | --- |
| `disk_full` | Free space on the disk of the servers folder, or lower `min_free_gb` if the game is small |
| `steam_login_failed` | Check the account name and password |
| `steam_rate_limited` | Steam refused too many logins; wait an hour before trying again |
| `steam_no_subscription` | The account does not own the game |
| `steam_guard_invalid`, `steam_guard_timeout` | The code was wrong, or none was sent within 5 minutes; start the install again |
| `steam_update_interrupted`, `steam_update_failed` | Steam stopped the download; try again later, or update with `validate` |
| `steamcmd_missing_libraries` | On Linux, SteamCMD needs 32-bit libraries: `sudo dpkg --add-architecture i386 && sudo apt-get update && sudo apt-get install lib32gcc-s1` (Debian, Ubuntu) or `sudo dnf install glibc.i686 libstdc++.i686` (Fedora, RHEL 9). RHEL 10 and its rebuilds have no 32-bit libraries and cannot run SteamCMD |
| `steamcmd_unavailable` | The host is not set up to run SteamCMD as `gameweaver-steam`; see [install Woven](install-woven.md) |
| `steam_link_planted` | Something created a link in the server's folder while SteamCMD ran; check the server's mods before installing again |

## Lists, favourites and private servers

- `GET /api/v1/servers` lists the servers you can see. Filter with `filter[game_id]`, `filter[host_id]`, `filter[state]`, `filter[owned]=true` and `filter[favorite]=true`, and search names with `q`
- `POST /api/v1/servers/<id>/favorite` adds a server you can see to your favourites; `DELETE` removes it
- `GET`, `PUT` and `DELETE /api/v1/servers/<id>/watch` read, start and stop your watch of a server you can see and return `{"watching": bool, "owner": bool}`; owners are always notified and `owner` is true for them
- A private server (`is_private`) is listed only for its owner, Admins and accounts with a grant on the server or its host. Anyone else who can view every server still reaches it by its id
- `POST /api/v1/servers/<id>/owner` with `{"user_id": "..."}` hands the server to another user account. Only the owner or an Admin can

## Delete a server

`DELETE /api/v1/servers/<id>` needs `server.delete`, which only the Admin level on the server (owners have it) or the Admin role include

1. The server is marked as being deleted and its desired state becomes stopped. Actions on it answer `409` from now on
2. Woven stops the server and removes its folder (`<servers_root>/<server id>`) and its launch files from the host. Links inside the folder are removed, never followed, so nothing outside the folder is touched
3. When that succeeds the server is removed from Gameweaver, with its sharing grants, its own override profile and its passwords. If the server cost currency, the cost is refunded once

Backups are kept unless you add `?delete_backups=true`; they are stored apart from the server folder and stay on the host. If stopping the server or removing the files fails, the deletion is given up, the server stays and the reason shows as its state reason; delete it again to retry, and the deletion carries on where it stopped. If files cannot be removed because of their permissions, run **Repair permissions** in the Files tab first. A server folder outside the host's current `servers_root` (after the setting changed) is left on disk. Per-server systemd drop-ins you added under `/etc/systemd/system/gw-game@<id>.service.d` are not removed. A server on a disabled host is removed from Gameweaver at once (`204`), because nothing can run on that host

## States and notifications

The state Woven reports - `not_installed`, `installing`, `stopped`, `starting`, `running`, `stopping`, `updating`, `crashed` or `failed` - shows as `actual_state`, with the reason (such as `user`, `crash`, `boot`, `host_reboot` or `reattached`) as `state_reason`. When a server crashes or fails, its owner and everyone who watches it (and can still view it) get a notification, at most once every 10 minutes per server; see [notifications](notifications.md#watch-a-server-or-host)

| State | Meaning |
| --- | --- |
| `starting` | The game process runs and is not ready yet. With reason `stalled` it has not become ready within its game's stall timeout; it keeps running |
| `running` | The game is ready: its port listens, its query answers or its console printed the ready line. With reason `unresponsive` its query stopped answering; it keeps running. With reason `degraded: <steps>` a helper process of a game with several launch steps is down; the game keeps running |
| `stopping` | A stop is in progress: the game gets its graceful stop time, then it is killed |
| `stopped` | Not running, or stopped on request |
| `crashed` | The game ended without a stop request; the exit code and the last console lines are kept with the report |
| `failed` | The game could not be started, or crashed too often and Woven stopped restarting it |

Starting a running server or stopping a stopped one does nothing and succeeds. A stop sends the game's stop command or signal, waits its graceful stop time plus 15 seconds, then kills the game and everything it started. A kill does that at once

A game with several launch steps (up to 4 per operating system) runs each step as its own process. They start in their startup order, each about 2 seconds after the one before it is up, and stop in the reverse order. The primary step is the game: the server's state, readiness and stop command come from it. Starting a `degraded` server starts only its helper steps that are down. When the game itself ends, its helpers are stopped too. If a step ends while the server starts, the start fails with `step_failed` and the steps already started are stopped

## Keeping servers running

Woven checks every game server when it starts and every 10 seconds after that

| What happened | What Woven does |
| --- | --- |
| Woven restarted or was updated and the server kept running | Re-attaches to it. The server is never restarted, stopped or started a second time |
| The server should run and is not running | Starts it |
| The server crashed (it ended without a stop request) | Restarts it after a short wait, see below |
| The host rebooted | Starts the server again if it should run. A reboot is not a crash: it does not count toward the crash limit and sends no crash notification. The restart limit still applies |
| The server runs although it should be stopped | Leaves it running and reports it on the host. Woven never stops a server on its own |
| A command is working on the server, such as an install, update or stop | Waits until the command finishes |
| Woven is stopped or uninstalled | Game servers keep running. Stop them first if they should not |
| A Windows host shuts down | Woven stops every running server with its graceful stop time before Windows continues, up to about 3 minutes in total |
| A Linux host shuts down | The service manager stops every server with its stop command or signal |

### Crash restarts

A crashed server is restarted after 5 seconds, then 15 seconds, 45 seconds, 2 minutes and 5 minutes for further crashes. After 5 restarts within 10 minutes Woven stops restarting it and the server shows as crashed. Start or restart the server, or change whether it should run, to clear this. A host reboot does not clear it. The count survives Woven restarts, so restarting Woven does not reset the limit

## The server page in the web interface

Servers lists every server you can see at `/servers`. Search, the state, game and host filters and the sort order are part of the address, so you can share a view. Tick servers to start or stop several at once; servers in another state are skipped. On a narrow screen the table becomes cards

A server opens at `/servers/<id>`. The header shows the name, game, host, the live state with its reason, the players online, and the address to connect to (with a copy button, and a Steam link for Steam games). Start, Stop and Restart wait while the server is changing state; Kill is in the menu behind the three dots and asks for confirmation, because a kill cannot be cancelled once sent. A server with several launch steps shows `Degraded` with the names of the steps that are down while the main process still runs; the list is stored with the server, so it survives a reload and is in `degraded_steps` of `GET /api/v1/servers/<id>` (empty in lists). When the game has a newer version, **Update available** opens a check that shows the players online, offers a backup first and, for Steam games, file verification

![Servers list](../images/screenshots/servers-list.png)

![Server overview](../images/screenshots/server-overview.png)

The header holds the server's state and its actions. **Edit** opens the Config tab in edit mode, where a bar that stays in view while you scroll has **Save** (all changes together) and **Cancel**. Leaving the page with unsaved changes asks first. The header also has a **Watch** button (**Watching** once on; owners see **Owner - always notified**) that decides whether you are told when the server crashes or a backup fails. Favourites, **Transfer ownership**, **Kill process** and **Delete server** are in the menu at the end of the header. Delete needs you to type the server name and says how many backups the server has; they are kept unless you tick the box

The tabs are part of the address (`?tab=`), so a reload or Back returns to the same tab

![Server configuration tab](../images/screenshots/server-config.png)

The Console, Files and Backups tabs appear only for accounts with `server.console.read`, `server.files.read` and `server.backup` on the server

| Tab | What it shows |
| --- | --- |
| Overview | Details, the allocated ports and a port test that compares them with what the host holds and lists firewall commands, update, and roll back for manual games |
| Console | Live output with search and download, and the command input; a selector appears when the server has several launch steps |
| Config | Name, player limit, memory and privacy, the write-only passwords, and every setting of the effective configuration with the layer it comes from (Default, Shared, Override). Edits are stored as the server's own override |
| Files | Browse the server folder, edit text files (a changed file is refused so you do not overwrite newer content), upload, download, rename, create folders, delete and repair permissions |
| Backups | Back up now, restore, download and delete backups, and the schedule |
| Mods | Install a Steam Workshop item, enable, update and remove mods. Mods run inside the game with the same rights as the game, so install only mods you trust |
| Metrics | Resource charts |
| Logs | Log files |
| Activity | Commands for this server with their phase and progress. Cancel is offered only for commands that can be cancelled, never for a kill. Finished commands are removed after the retention period an administrator sets (30 days by default) |
| Schedules | Scheduled tasks for the server |
| Permissions | Who has access to the server, by role and by user, with their level |

Buttons you may not use are left out from the start: the page asks `GET /api/v1/servers/<id>/permissions`, which lists what you hold on this server, and shows only those actions. Buttons that are allowed but cannot run now are switched off with the reason once the server has refused them. Passwords are never shown; a field only sets a new value or clears the old one

![Server console](../images/screenshots/server-console.png)

## What happens when the Gameweaver server is unreachable

Woven keeps managing the servers it already knows: it restarts crashed servers and brings servers back after a reboot. It never downloads anything while offline. Start and stop requests made while a host is offline reach it as soon as it reconnects

Back to the [user guide](README.md)
