# Hosts

Audience: people who run game hosts

A host is a machine that runs Woven and your game servers. This page shows how to add, check, share and remove one

## Add a host

1. Open **Hosts** and choose **Add host** (needs `host.enroll`)
2. Enter a name (optional) and the token lifetime, then choose **Create token**
3. Choose **From this server** or **From GitHub or GitLab**, then **Linux** or **Windows**
4. Copy the **Install command** and run it on the new host
5. Paste the **one-time token** when the script asks for it
6. Wait for **Connected**

The one command downloads, installs and configures Woven, in the same version as your server. The token works once and is shown only in this dialog

For the requirements, the choice between the tabs and other ways to install, see [install Woven](install-woven.md#install-woven-with-one-command)

## Find a host

Open **Hosts**. Choose **Grid** or **Table**, filter by status or search by name

![Hosts page with three online hosts](../images/screenshots/admin-hosts.png)

## Check a host

Open the host. Its tabs:

| Tab | Shows |
| --- | --- |
| **Overview** | System and Woven version, live CPU, memory, disk and network, history, the servers on the host |
| **Inventory** | Operating system, hardware, disks and network |
| **Ports** | Port ranges and the ports servers hold |
| **Sharing and limits** | Who may create servers, and how many |
| **Permissions** | Who has access |
| **Diagnostics** | Connection, certificate and recent errors |

Warnings show in a box under the host name

![Overview of a host with its load and usage charts](../images/screenshots/admin-host-detail.png)

## Watch a host

Choose **Watch** in the header to be told when the host goes offline. Owners are always told

## Rename a host

Choose **Rename** in the header (needs `host.manage`)

## Set port ranges

1. Open the **Ports** tab
2. Enter **Port ranges**, for example `27015-27050,7777` (ports 1024 to 65535)
3. Choose **Save**

New servers get the lowest free ports. A host without ranges gives its servers no ports

## Sharing and limits

A host is **private** (only people with a grant can create servers) or **public** (everyone signed in can). New hosts are private unless an admin changes **Default host visibility**

1. Open the **Sharing and limits** tab (needs `host.manage`)
2. Set **Visibility** and any limits, then choose **Save**

| Field | Meaning |
| --- | --- |
| Most servers on the host, Most servers per account | Empty means no limit |
| CPU kept free (%), Memory kept free (MB), Disk kept free (GB) | A new server is refused if it would use this reserve |

A public host lets other people's servers and mods reach the files of yours. Share only with people you trust. See [game isolation](game-isolation.md)

To give one person access, use the **Permissions** tab instead. See [permissions](permissions.md#share-a-host-server-or-profile)

## Update Woven

- One host: open it and choose **Update Woven to \<version>** in the header
- Several hosts: choose **Update Woven** on the **Hosts** page, pick the hosts and set **Hosts per stage**

Game servers keep running. A failed update is rolled back. See [Woven updates](updates.md#woven-updates-for-hosts)

## Disable or delete a host

On the **Overview** tab, under **Danger zone** (needs `host.manage`):

- **Disable** disconnects the host until it is enrolled again
- **Delete** removes the host and its grants

## Fix warnings and offline hosts

| You see | Do this |
| --- | --- |
| Offline | Check that Woven runs and can reach the server. The **Diagnostics** tab shows the last connection error |
| Game isolation is off | Use only on a machine you trust fully. See [game isolation](game-isolation.md#turn-isolation-off) |
| Ownership drift in the game folders | Choose **Repair permissions** on the server's **Files** tab, or fix it on the host |
| Client certificate expires soon or expired | A connected host renews it. A host that stays offline must be enrolled again |

The last connection error is cleared when the Gameweaver server restarts

## What a host reports

Operating system, CPU, memory, disks, network addresses, Woven version and how it was installed, and installed game servers. It does not report MAC addresses, serial numbers or graphics cards

## Live metrics

CPU, memory and network values arrive every 15 seconds while the host is connected. History is kept for 14 days (setting **Host metric history (days)**)

## Who can do what

| Action | Needs |
| --- | --- |
| See a host | `host.view` |
| Rename, ports, sharing, limits, disable, delete | `host.manage` |
| Update Woven | `host.manage`, and a fresh code if you use a second factor |
| Add and remove grants | `host.permissions` |
| Add a host | `host.enroll` |
| Transfer ownership | The owner or an admin |

## API

| Call | Purpose |
| --- | --- |
| `GET /api/v1/hosts`, `GET /api/v1/hosts/{id}` | List (`filter[status]`, `filter[version]`, `filter[owner]`, `q`) and read |
| `PATCH /api/v1/hosts/{id}` | Change `name`, `port_ranges` or `owner_id`, all of them or none. 409 when another request changed the owner first |
| `GET /api/v1/hosts/{id}/metrics?range=1h` | History for `5m`, `1h`, `24h` or `7d` |
| `GET`, `PUT /api/v1/hosts/{id}/allotment` | Sharing and limits; making a host public needs `"confirm_public": true` |
| `GET`, `PUT`, `DELETE /api/v1/hosts/{id}/watch` | Your watch |
| `POST /api/v1/hosts/{id}/woven-update` | Update one host with `version` |
| `POST /api/v1/hosts/woven-update` | Update up to 500 `host_ids` |

Back to the [user guide](README.md)
