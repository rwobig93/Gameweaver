# Hosts

Audience: people who install and run Gameweaver

A host is a machine that runs Woven and your game servers. This page covers what a host reports to the server, how to read it and what you can change

## The hosts pages

**Hosts** in the navigation lists every host you can see, as a table or as cards. The table shows status, name, system, Woven version with an **Update available** badge, last seen, the number of servers and the current CPU and memory use. The cards show CPU and memory rings and the network rate; an offline host shows when it was last seen instead. Filter by status, search by name and sort from the table headers.

![Hosts list](../images/screenshots/hosts-list.png)

**Add host** (needs `host.enroll`) asks for an optional name and a token lifetime of 1 to 1440 minutes, then creates a one-time token. The dialog shows the enroll command for Linux and Windows with a copy button, the token itself and the time left. Run the command on the host; the dialog changes from **Waiting for Woven to connect** to **Connected** with the host name when it arrives. The token is shown only in this dialog: close it and it is gone, so create a new one if you need it again

![Add host dialog](../images/screenshots/host-add.png)

Open a host to see:

- **Header**: status, Woven version and update badge, protocol version, uptime, a **Watch** button (**Watching** once on; owners see **Owner - always notified**) that decides whether you are told when the host goes offline, and the **Rename**, **Disable** and **Delete** actions (they need `host.manage`). Disable and Delete ask for confirmation, and deleting asks you to type the host name
- **Overview**: live CPU, memory and disk use, the current network rate in and out, history charts for 5 minutes to 7 days, and the servers on the host
- **Inventory**: general facts, operating system, hardware (CPU, memory, disks) and network interfaces
- **Ports**: the ranges the server may allocate from (for example `27015-27050,7777`; ports from 1024 to 65535) and the ports servers hold now, marked when one lies outside the ranges
- **Sharing and limits**: who may create servers on the host, how many fit and how much of the host stays free; see [sharing and limits](#sharing-and-limits)
- **Permissions**: who holds grants on the host; with `host.permissions` you can add and remove grants here
- **Diagnostics**: connection state, last seen, protocol, the client certificate's end date, the warnings the host reports, rolled-back Woven versions and the last connection error
- **Warnings**: when the host reports one, a box under the header names it; see [what a host reports](#what-a-host-reports)

![Host detail](../images/screenshots/host-detail.png)

## Sharing and limits

A host is **public** or **private**. On a public host every signed-in account can create servers without a grant; on a private host only accounts with a create grant can, and everyone else does not see the host in the create wizard. New hosts start with the visibility of the `hosts.default_visibility` setting, which is private until an admin changes it, so an owner has to opt in to sharing a host; hosts that existed before this setting was introduced are private too. The host's header shows its visibility

A public host extends your trust: other accounts' servers and their mods run as the same game user in the same servers directory as yours, so they can read and change each other's files and yours. Make a host public only for people you trust with it. See [game servers on one host share trust](security.md#game-servers-on-one-host-share-trust). Switching a host to public asks you to confirm this, and the page keeps showing the note while the host is public

On the **Sharing and limits** tab (needs `host.manage`; `host.view` can read it) you set:

| Field | Meaning |
| --- | --- |
| Visibility | Public or private |
| Most servers on the host | Creates are refused once the host holds this many servers; empty for no limit |
| Most servers per account | The same for one account's servers on the host; empty for no limit |
| CPU kept free (%) | A create is refused while the host's CPU use leaves less than this free |
| Memory kept free (MB) | Free memory must cover what the game needs plus this |
| Disk kept free (GB) | Free disk must cover what the game needs plus this |

The tab shows how many servers the host holds and how many accounts own them. The create wizard keeps a host that cannot take the game in the list, disabled, with the reason: the host has reached its server limit, you have reached yours, or it lacks memory, disk or CPU. What a game needs comes from its definition (`requires.min_ram_mb` and `min_disk_gb`); the free figures come from the host's latest live sample, so a host that has not reported one yet is not refused for resources. A create the host cannot take is refused with `409` and `host_server_limit`, `host_user_limit`, `host_not_enough_ram`, `host_not_enough_disk` or `host_not_enough_cpu`

## What a host reports

When Woven connects it sends an inventory, and it sends it again whenever the server asks for a refresh

- Operating system name and version, kernel, architecture and host name
- CPU model and core count, total memory
- Disks: mount point, file system, total and free space. Memory-backed and system file systems are left out
- Network interfaces and their addresses. MAC addresses are never reported, nor are serial numbers or other hardware identifiers
- The Woven version and commit, the target it was built for (for example `x86_64-unknown-linux-gnu`) and how it was installed
- Game servers installed on the host. Their disk use is not measured yet
- GPUs are not reported

Woven also reports standing warnings. A host page shows them in a box under its name:

| Warning | Meaning |
| --- | --- |
| Game isolation is off | The host runs with isolation `none`: game servers run as the Woven account, so a game that is compromised reaches Woven's own files. Use it only on a machine you trust fully |
| Ownership drift in the game folders | A game folder on the host has an owner or permissions Woven did not set. The message names the finding. Use **Repair permissions** on the server's Files tab or fix it on the host |
| Client certificate expires soon / expired | Woven's certificate ends within 7 days or has ended. A connected host renews it by itself; a host that stays offline must be enrolled again. The date is on the Diagnostics tab |

The server uses this to show the host, to check hardware before it places a game server and to find the right Woven update for the host

## Live metrics

While a host is connected it sends an average every 15 seconds, taken from a reading every 5 seconds

- CPU use across all cores
- Memory in use and total memory
- Network receive and send rate in bytes per second, summed over all interfaces except loopback. These are rates, not totals since boot
- Free space per disk, uptime and, on Linux, the load average

The latest sample is kept in memory and pushed to the browser on the host's realtime topic. It is not stored. Once a minute the server stores the average of that minute for CPU, memory in use and both network rates, and keeps these for 14 days. Administrators change this with the `metrics.host_retention_days` setting (1 to 365)

## Woven version and updates

Every host shows the Woven version it reported, its install kind and its target. The install kind says how Woven was installed and decides which update the server can offer:

| Install kind | Installed with |
| --- | --- |
| `tarball` | the Linux tarball and install script |
| `deb`, `rpm` | the Linux packages |
| `zip`, `nsis` | the Windows zip or installer |
| `unmanaged` | no installer marker was found, so Woven cannot update itself |

The server compares the host's version with its update target: by default the Woven version bundled with the server, or the latest release when `updates.woven_source` is `release` (see [Woven updates for hosts](updates.md#woven-updates-for-hosts)):

| Update state | Meaning |
| --- | --- |
| `available` | the host is older than its target; the host page offers **Update Woven** |
| `up_to_date` | same version |
| `newer_than_target` | the host is newer than its target (for example after a server rollback); it is never downgraded |
| `unavailable` | no target can be offered, with the reason: an `unmanaged` install, a version the server cannot read, a missing or invalid bundle, or no package for the host's install kind and system |

`previously_failed` is set when the host already tried to update to this version and rolled back. The version column of the hosts list shows the reported version and an **Update to <version>** badge when an update is available. To update, see [Update Woven on a host](updates.md#update-woven-on-a-host)

## Why a host is offline

A host is `online` while its Woven session is open, `offline` when it is not and `disabled` after you disabled it. For an offline host the detail shows the last connection failure the server saw: where it failed (`tls`, `certificate`, `handshake` or `session`), when and why. This is kept in the server's memory, so it is empty after a server restart until the host tries again

## Who can do what

| Action | Needs |
| --- | --- |
| See a host, its inventory, metrics and history | `host.view` on the host |
| Rename a host (**Rename**), set its port ranges, visibility, limits and reserves | `host.manage` on the host |
| Update Woven on a host, alone or in a bulk update | `host.manage` on every host, and a fresh MFA code when you use MFA (`auth.stepup.updates`) |
| See who a host is shared with, add or remove a grant on the Permissions tab | `host.permissions` on the host |
| Create servers on a public host | any signed-in account |
| Transfer ownership | to be the owner or an Admin |
| Enroll, disable or remove a host | see [install Woven](install-woven.md) and [permissions](permissions.md) |

The host list only holds the hosts you can see. Buttons for actions you may not do are left out of the page. The pickers that choose a person to share with search display names only (at least 2 characters, at most 10 matches) and are open to accounts that may manage users, roles or permissions

## API

| Call | Purpose |
| --- | --- |
| `GET /api/v1/hosts` | List hosts. Filters `filter[status]` (`online`, `offline`, `disabled`), `filter[version]` and `filter[owner]`; `q` searches the name; sort by `name` (default), `status`, `last_seen_at`, `created_at` or `woven_version` |
| `GET /api/v1/hosts/{id}` | One host with inventory, live metrics, protocol version, update state and last connection error |
| `GET /api/v1/hosts/{id}/metrics?range=1h` | Metric history for `5m`, `1h` (default), `24h` or `7d`, in steps of 1, 1, 5 and 30 minutes |
| `GET`, `PUT /api/v1/hosts/{id}/allotment` | Read or replace `visibility`, `max_servers`, `max_servers_per_user`, `reserve_cpu_pct`, `reserve_ram_mb` and `reserve_disk_gb`; switching private to public needs `"confirm_public": true` |
| `GET`, `PUT`, `DELETE /api/v1/hosts/{id}/watch` | Read, start and stop your watch of a host you can see; returns `{"watching": bool, "owner": bool}` |
| `PATCH /api/v1/hosts/{id}` | Change `name`, `port_ranges` (such as `27015-27050,7777`) or `owner_id` |
| `POST /api/v1/hosts/{id}/woven-update` | Push the host's Woven target: `{"version", "confirm_previously_failed"}`; 202 with `command_id` and `source` (`server`, `release` or `release_fallback`); 409 `update_target_changed`, `update_unavailable`, `update_previously_failed` or `woven_update_in_progress` |
| `POST /api/v1/hosts/woven-update` | Push `version` to up to 500 `host_ids`; each host is `queued` or `skipped` with its code and reason; 404 or 403 when one host is not yours to manage, and nothing is queued |

Back to the [user guide](README.md)
