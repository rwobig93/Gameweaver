# Activity

Audience: people who run game servers

An activity is one job on a host, such as an install, a start or a backup. Activities wait until the host is connected, run one at a time per server and report progress live

## Follow or cancel an activity

1. Open the server
2. Open the **Activity** tab. **Recent activity** shows the progress
3. Choose **Cancel** to stop one

A queued activity is cancelled at once. A running one shows `cancelled` when the host confirms. Kills, console commands and file listings cannot be cancelled

Cancelling needs the same permission as starting the action

The [dashboard](getting-around.md#dashboard) shows running activities and recent failures

## Who sees what

- Server activities: anyone who can view the server
- Host activities, such as Woven updates: people who can manage the host, and admins

## States

| State | Meaning |
| --- | --- |
| `queued` | Waiting for the host or for the server's previous activity |
| `dispatched`, `acked` | Sent to the host, and taken by it |
| `running` | In progress |
| `succeeded` | Done |
| `failed` | The error code and message say why |
| `cancelled` | Stopped on request |
| `expired` | The host stopped reporting, or it took too long |

When a host goes quiet, safe activities such as a start are tried again. Installs, restarts and restores are not: they expire and you get a notification. Check the server before you start them again

## Steam Guard codes

When an install waits for a code, the **Activity** tab shows a box for it. See [enter a Steam Guard code](steam.md#enter-a-steam-guard-code)

## History

Finished activities are kept for 30 days. Change this with **Finished activity history (days)** under [settings](admin.md#change-settings)

## API

| Call | Purpose |
| --- | --- |
| `GET /api/v1/activity` | List. Filters `filter[server_id]`, `filter[host_id]`, `filter[state]`, `filter[kind]`, `q` |
| `GET /api/v1/activity/{id}` | One activity |
| `POST /api/v1/activity/{id}/cancel` | Cancel |
| `POST /api/v1/activity/{id}/steam-guard` | Send `{"code": "..."}` to a waiting install |

Live updates arrive on the server's realtime topic

Back to the [user guide](README.md)
