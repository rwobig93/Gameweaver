# Activity

Audience: people who install and run Gameweaver

Everything Gameweaver asks a host to do - install, start, stop or update a game server, apply configuration, take a backup, update Woven - is an activity. Activities wait in a queue until the host is connected, run one at a time per game server and report their progress live

## Who sees what

- Activities of a game server are visible to anyone who can view that server
- Host-wide activities, such as Woven updates, are visible only to people who can manage the host (`host.manage`) and to Admins
- Every activity records who started it, or that the server started it itself

## States

| State | Meaning |
| --- | --- |
| `queued` | Waiting for the host, or for the server's previous activity to finish |
| `dispatched` | Sent to the host |
| `acked` | The host took it |
| `running` | The host is working on it; phase and percent show how far it got |
| `succeeded` | Done |
| `failed` | The host reported an error; the error code and message say why |
| `cancelled` | Stopped on request |
| `expired` | The host stopped reporting on it, or it missed its deadline |

When a host stops reporting on an activity for about a minute, safe activities such as starting a server or listing files are tried again, up to 3 times. Activities that are not safe to repeat, such as installs, restarts and restores, expire instead and you get a notification; check the server and start them again if needed. If the host later reports that an expired activity finished, it is shown as succeeded and marked as completed after expiry

A Woven update has 15 minutes to finish. It succeeds when the host reconnects with the new version and fails when the host reports that it rolled back

## Cancel an activity

A queued activity is cancelled at once. A running one is asked to stop and shows `cancelled` when the host confirms. To cancel you need the permission that matches the activity: stopping the server for starts, stops and restarts, editing it for installs, updates and configuration, deleting it for uninstalls, backups for backups, writing files for file changes, and managing the host for Woven updates. Console input, RCON commands, read-only activities such as file listings and kills cannot be cancelled: a kill always runs once it is queued

## History

Finished activities are kept for 30 days. Once a day the `commands.retention` job deletes activities that succeeded, failed, were cancelled or expired more than that long ago; queued and running activities are never deleted. An Admin changes the period with the `commands.retention_days` setting (1 to 365); see [configuration](configuration.md#runtime-settings)

## Steam Guard codes

When an install or update logs in to Steam with Steam Guard, the host waits for a code. Only the person who started the activity or the owner of the Steam account can send it, within 5 minutes. The code is sent to the host and never stored in plain text.

In the web interface the activity shows a **Steam Guard code** box while the host waits. Type the code (letters and digits) and select **Send code**; if you are not allowed to send it, the page says so

## API

| Call | Purpose |
| --- | --- |
| `GET /api/v1/activity` | List activities. Filters `filter[server_id]`, `filter[host_id]`, `filter[state]`, `filter[kind]`; `q` searches the kind and message; sort by `created_at` (default, newest first), `updated_at`, `state` or `kind` |
| `GET /api/v1/activity/{id}` | One activity |
| `POST /api/v1/activity/{id}/cancel` | Cancel; `409` with `not_cancellable` or `already_finished` when it cannot |
| `POST /api/v1/activity/{id}/steam-guard` | Send `{"code": "..."}` to a waiting install or update; `403` `steam_guard_forbidden` for anyone but its starter or the Steam account's owner |

Live updates arrive as `activity` events on the server's realtime topic, and on `jobs` for holders of `jobs.manage`

Back to the [user guide](README.md)
