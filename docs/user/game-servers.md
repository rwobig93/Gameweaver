# Game servers

Audience: people who install and run Gameweaver

Each game server has a desired state: running or stopped. Starting or stopping a server sets it, and Woven on the host keeps the server in that state on its own, also while the host cannot reach the Gameweaver server

## Create a server

Send `POST /api/v1/servers` with a `name` (1 to 64 characters), the `host_id`, the `game_id` and, optionally, a `shared_profile_id`, `is_private`, `eula_accepted` and the passwords `password`, `admin_password` and `rcon_password`

- You need `server.create` on the host, or `server.create` and `host.view` everywhere. The Operator role has both
- The game must run on the host's operating system, and the host must have connected at least once so its operating system is known
- You become the owner and get the Admin level on the new server
- An RCON password is generated when you do not set one
- For a manual game, the game needs a current file, and a game with a licence (such as the Minecraft EULA) needs `eula_accepted: true`; otherwise the answer is `409` with `no_game_file` or `acceptance_required` and nothing is created
- The answer is `202` with the server and the `activity_id` of its install. Follow the install under [activity](activity.md)
- Send an `Idempotency-Key` header to make a retried request safe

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

Before a start or restart of an installed server, and after you change its override or shared profile, Gameweaver sends the host the configuration files with your settings filled in (name, ports, passwords, licence acceptance). Settings that have no value yet, such as the player limit, are not written

A server left running is started again after its host reboots, because running is its desired state. Stopping or killing it is what keeps it down

## Settings and passwords

- `GET /api/v1/servers/<id>` returns the server with its version in the `ETag` header. Passwords are never returned, only whether each is set (`password_set`, `admin_password_set`, `rcon_password_set`)
- `PATCH /api/v1/servers/<id>` changes the `name`, the `shared_profile_id` (`null` removes it), the server's own `override`, `is_private` and `eula_accepted`. Send the version you read as an `If-Match` header or as `expected_version`. If someone changed the server since, the answer is `412` with code `version_conflict` and the current server; without a version it is `428`. Needs `server.edit`
- `PUT /api/v1/servers/<id>/secrets/<kind>` with `{"value": "..."}` sets the `password`, `admin_password` or `rcon_password`; `{"value": null}` clears it. A password has 1 to 128 characters, no control characters, and does not start with `-` or `@`. It is encrypted at rest and never shown again. Needs `server.edit`
- `GET /api/v1/servers/<id>/effective-config` shows the configuration the server runs with: the game default, its shared profile and its override, with the layer each value came from (see [profiles](profiles.md)). Passwords appear only as placeholders such as `{{gw.password}}`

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
| Run an RCON command | `POST /api/v1/servers/<id>/rcon` with `{"command": "..."}` | `server.console.write` |

Every server level except View includes reading the console; only Edit and Admin (owners hold Admin) include writing to it

- Lines are numbered and the numbers keep growing across restarts of the game. `since_seq` returns only the lines after that number; `truncated: true` means some of them were already dropped from memory. Subscribe to the topic with the returned `topic_seq` and `epoch` to continue without a hole
- Output is untrusted text from the game. Control characters, terminal escape sequences other than colours and bidirectional overrides are removed, and a line is cut at 4 KiB
- Lines lost on the way, for example when the host could not keep up with a burst, show up as gaps with the number of lost lines when it is known. Lines written while Woven was stopped are delivered when it starts again, as long as the game kept running
- Console input and RCON commands are one line of at most 1 KiB without line breaks or control characters (`400` otherwise). The server must be running on a connected host (`409` with `server_not_running` or `host_offline`). Console input answers `202` with the `activity_id` that carries it to the host
- RCON waits for the game's reply and answers `200` with the `output` (at most 64 KiB, `truncated` when cut). Woven connects to the server's RCON port on the host's own loopback interface with its RCON password, so the game needs RCON enabled on that port. Failures answer `502` with a code such as `rcon_auth_failed`, `rcon_unreachable` or `rcon_not_configured`; no reply within 20 seconds answers `504` with `rcon_timeout`
- Every console line and RCON command is recorded in the [audit log](audit.md) with the actor. Values that look like passwords or tokens, such as the word after `password` or the value of `token=...`, are replaced with `[redacted]`. Other text is recorded as typed, so do not type secrets into the console that do not follow those patterns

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
- A private server (`is_private`) is listed only for its owner, Admins and accounts with a grant on the server or its host. Anyone else who can view every server still reaches it by its id
- `POST /api/v1/servers/<id>/owner` with `{"user_id": "..."}` hands the server to another user account. Only the owner or an Admin can

## Delete a server

`DELETE /api/v1/servers/<id>` needs `server.delete`, which only the Admin level on the server (owners have it) or the Admin role include

1. The server is marked as being deleted and its desired state becomes stopped. Actions on it answer `409` from now on
2. Woven stops the server and removes its files from the host
3. When that succeeds the server is removed from Gameweaver, with its sharing grants, its own override profile and its passwords

Backups are kept unless you add `?delete_backups=true`. If removing the files fails, the deletion is given up, the server stays and the reason shows as its state reason; delete it again to retry. A server on a disabled host is removed from Gameweaver at once (`204`), because nothing can run on that host

## States and notifications

The state Woven reports - `not_installed`, `installing`, `stopped`, `starting`, `running`, `stopping`, `updating`, `crashed` or `failed` - shows as `actual_state`, with the reason (such as `user`, `crash`, `boot`, `host_reboot` or `reattached`) as `state_reason`. When a server crashes or fails, its owner and everyone granted to view it on the server or its host get a notification, at most once every 10 minutes per server

| State | Meaning |
| --- | --- |
| `starting` | The game process runs and is not ready yet. With reason `stalled` it has not become ready within its game's stall timeout; it keeps running |
| `running` | The game is ready: its port listens, its query answers or its console printed the ready line. With reason `unresponsive` its query stopped answering; it keeps running |
| `stopping` | A stop is in progress: the game gets its graceful stop time, then it is killed |
| `stopped` | Not running, or stopped on request |
| `crashed` | The game ended without a stop request; the exit code and the last console lines are kept with the report |
| `failed` | The game could not be started, or crashed too often and Woven stopped restarting it |

Starting a running server or stopping a stopped one does nothing and succeeds. A stop sends the game's stop command or signal, waits its graceful stop time plus 15 seconds, then kills the game and everything it started. A kill does that at once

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

## What happens when the Gameweaver server is unreachable

Woven keeps managing the servers it already knows: it restarts crashed servers and brings servers back after a reboot. It never downloads anything while offline. Start and stop requests made while a host is offline reach it as soon as it reconnects

Back to the [user guide](README.md)
