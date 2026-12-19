# Game servers

Audience: people who install and run Gameweaver

Each game server has a desired state: running or stopped. Starting or stopping a server sets it, and Woven on the host keeps the server in that state on its own, also while the host cannot reach the Gameweaver server

## Create a server

Send `POST /api/v1/servers` with a `name` (1 to 64 characters), the `host_id`, the `game_id` and, optionally, a `shared_profile_id`, `is_private`, `eula_accepted` and the passwords `password`, `admin_password` and `rcon_password`

- You need `server.create` on the host, or `server.create` and `host.view` everywhere. The Operator role has both
- The game must run on the host's operating system, and the host must have connected at least once so its operating system is known
- You become the owner and get the Admin level on the new server
- An RCON password is generated when you do not set one
- The answer is `202` with the server and the `activity_id` of its install. Follow the install under [activity](activity.md)
- Send an `Idempotency-Key` header to make a retried request safe

## Actions

Each action answers `202` with the `activity_id` of the activity that carries it out

| Action | Route | Permission | Desired state afterwards |
| --- | --- | --- | --- |
| Install the game files | `POST /api/v1/servers/<id>/install` | `server.edit` | Unchanged |
| Update the game files (`?validate=true` also checks existing files) | `POST /api/v1/servers/<id>/update` | `server.edit` | Unchanged |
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
