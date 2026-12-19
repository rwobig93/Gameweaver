# Hosts

Audience: people who install and run Gameweaver

A host is a machine that runs Woven and your game servers. This page covers what a host reports to the server, how to read it and what you can change

## The hosts pages

**Hosts** in the navigation lists every host you can see, as a table or as cards. The table shows status, name, system, Woven version with an **Update available** badge, last seen, the number of servers and the current CPU and memory use. The cards show CPU and memory rings and the network rate; an offline host shows when it was last seen instead. Filter by status, search by name and sort from the table headers.

**Add host** (needs `host.enroll`) asks for an optional name and a token lifetime of 1 to 1440 minutes, then creates a one-time token. The dialog shows the enroll command for Linux and Windows with a copy button, the token itself and the time left. Run the command on the host; the dialog changes from **Waiting for Woven to connect** to **Connected** with the host name when it arrives. The token is shown only in this dialog: close it and it is gone, so create a new one if you need it again

Open a host to see:

- **Header**: status, Woven version and update badge, protocol version, uptime, and the **Disable** and **Delete** actions. Both ask for confirmation, and deleting asks you to type the host name
- **Overview**: live CPU, memory and disk use, the current network rate in and out, history charts for 5 minutes to 7 days, and the servers on the host
- **Inventory**: general facts, operating system, hardware (CPU, memory, disks) and network interfaces
- **Ports**: the ranges the server may allocate from (for example `27015-27050,7777`; ports from 1024 to 65535) and the ports servers hold now, marked when one lies outside the ranges
- **Permissions**: who holds grants on the host
- **Diagnostics**: connection state, last seen, protocol, rolled-back Woven versions and the last connection error

## What a host reports

When Woven connects it sends an inventory, and it sends it again whenever the server asks for a refresh

- Operating system name and version, kernel, architecture and host name
- CPU model and core count, total memory
- Disks: mount point, file system, total and free space. Memory-backed and system file systems are left out
- Network interfaces and their addresses. MAC addresses are never reported, nor are serial numbers or other hardware identifiers
- The Woven version and commit, the target it was built for (for example `x86_64-unknown-linux-gnu`) and how it was installed
- Game servers installed on the host. Their disk use is not measured yet
- GPUs are not reported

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

The server compares the host's version with its own, which is the Woven version bundled with it:

| Update state | Meaning |
| --- | --- |
| `available` | the host is older than the server |
| `up_to_date` | same version |
| `newer_than_target` | the host is newer than the server |
| `unavailable` | an `unmanaged` install, or a version the server cannot read |

`previously_failed` is set when the host already tried to update to this version and rolled back

## Why a host is offline

A host is `online` while its Woven session is open, `offline` when it is not and `disabled` after you disabled it. For an offline host the detail shows the last connection failure the server saw: where it failed (`tls`, `certificate`, `handshake` or `session`), when and why. This is kept in the server's memory, so it is empty after a server restart until the host tries again

## Who can do what

| Action | Needs |
| --- | --- |
| See a host, its inventory, metrics and history | `host.view` on the host |
| Rename a host, set its port ranges | `host.manage` on the host |
| Transfer ownership | to be the owner or an Admin |
| Enroll, disable or remove a host | see [install Woven](install-woven.md) and [permissions](permissions.md) |

The host list only holds the hosts you can see

## API

| Call | Purpose |
| --- | --- |
| `GET /api/v1/hosts` | List hosts. Filters `filter[status]` (`online`, `offline`, `disabled`), `filter[version]` and `filter[owner]`; `q` searches the name; sort by `name` (default), `status`, `last_seen_at`, `created_at` or `woven_version` |
| `GET /api/v1/hosts/{id}` | One host with inventory, live metrics, protocol version, update state and last connection error |
| `GET /api/v1/hosts/{id}/metrics?range=1h` | Metric history for `5m`, `1h` (default), `24h` or `7d`, in steps of 1, 1, 5 and 30 minutes |
| `PATCH /api/v1/hosts/{id}` | Change `name`, `port_ranges` (such as `27015-27050,7777`) or `owner_id` |

Back to the [user guide](README.md)
