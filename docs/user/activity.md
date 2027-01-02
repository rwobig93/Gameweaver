# Activity

Audience: people who run game servers

An activity is one job on a host, such as an install, a start or a backup. Activities wait until the host is connected, run one at a time per server and report progress live

## Follow or cancel an activity

1. Open the server
2. Open the **Activity** tab. **Recent activity** shows the progress
3. Choose **Cancel** to stop one

A queued activity is canceled at once. A running one shows `canceled` when the host confirms. Kills, console commands and file listings cannot be canceled

Canceling needs the same permission as starting the action

## All activities

**Activity** in the navigation lists the activities of every server and host you can see, newest first. Each row links to its server and host, and has the same progress, **Cancel** and Steam Guard box as the server's tab

- Search by kind or message, and filter by state (**Not finished** covers waiting and running) or by last change: 24 hours or 7 days
- Short lookups, such as file lists and log reads, are hidden. Turn on **Show short lookups** to see them
- The filters are part of the address, so you can copy and share it
- The list refreshes by itself. When a refresh fails, the last list stays with a notice and **Retry**

The [dashboard](getting-around.md#dashboard) counts unfinished activities and the failures of the last 24 hours, without short lookups, and links to this page

## Who sees what

- Server activities: anyone who can view the server. Those of a private server appear in the list only for people with access to that server or its host, and admins
- Activities of a deleted server: people who can view every server or every server of its host, and admins. When the server was private, only people with access to its host, and admins. That also applies to servers deleted before version 0.5.0, because it is not known whether they were private
- Host activities, such as Woven updates: people who can manage the host, and admins

## States

| State | Meaning |
| --- | --- |
| `queued` | Waiting for the host or for the server's previous activity |
| `dispatched`, `acked` | Sent to the host, and taken by it |
| `running` | In progress |
| `succeeded` | Done |
| `failed` | The error code and message say why |
| `canceled` | Stopped on request |
| `expired` | The host stopped reporting, or it took too long |

When a host goes quiet, safe activities such as a start are tried again. Installs, restarts and restores are not: they expire and you get a notification. Check the server before you start them again

## Steam Guard codes

When an install waits for a code, the **Activity** tab shows a box for it. See [enter a Steam Guard code](steam.md#enter-a-steam-guard-code)

## History

Finished activities are kept for 30 days. Change this with **Finished activity history (days)** under [settings](admin.md#change-settings)

## API

| Call | Purpose |
| --- | --- |
| `GET /api/v1/activity` | List. Filters `filter[server_id]`, `filter[host_id]`, `filter[kind]`, `filter[state]` (`open` or states separated by commas), `filter[since]` (`24h`), `filter[lookups]=false`, `q` |
| `GET /api/v1/activity/{id}` | One activity |
| `POST /api/v1/activity/{id}/cancel` | Cancel |
| `POST /api/v1/activity/{id}/steam-guard` | Send `{"code": "..."}` to a waiting install |

Live updates arrive on the server's realtime topic

Back to the [user guide](README.md)
