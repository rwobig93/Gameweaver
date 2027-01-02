# Game servers

Audience: people who run game servers

This page shows how to create, start, change and delete a game server. Related pages: [console and files](console-and-files.md), [schedules](schedules.md), [Steam games and accounts](steam.md), [backups](backups.md) and [mods](mods.md)

All game servers on one host share trust, so a hostile mod in one can read and change the files of the others. See [game isolation](game-isolation.md)

## Create a server

1. Open **Servers** and choose **New server**
2. Follow the five steps of the [create wizard](first-game-server.md)

You become the owner of the new server. To create one with a script, use the [API](#api)

## Find a server

1. Open **Servers**
2. Search by name, or filter by **State**, **Game** or **Host**

The search and filters are part of the address, so you can share a view. On a narrow screen the table becomes a list of cards

![Servers page with eight servers in different states](../images/screenshots/user-servers.png)

## Start, stop and restart

1. Open the server
2. Choose **Start**, **Stop** or **Restart** in the header

To start or stop several servers, tick them in the list and choose **Start selected** or **Stop selected**

A stop sends the game its stop command and waits before it forces the game to close. To close it at once, open the menu at the end of the header and choose **Kill process**. A kill cannot be canceled

![Page of a running game server with its details and ports](../images/screenshots/overview-server.png)

### First start of a game that needs a save

Some games start only from a save that they make with a command of their own, for example Factorio. Gameweaver runs that command when you start the server and the save is missing. The first start takes longer then. To use a save you have, upload it to the folder of the saves before the first start

For some games any save in that folder counts, for others only one with the name the game expects. The **Startup** tab of the game's profile shows which: "Runs before the first start, while `saves/world.zip` is missing and there is no file like `saves/*.zip`"

- When the command fails, the start fails with the reason. Its log is in the **Logs** tab. A file it left behind gets the ending `.unfinished`
- When Gameweaver cannot tell whether there is a save, for example because the folder is a link or holds thousands of other files, it does not start the server and shows the reason
- Only **Start** and **Restart** in the web UI make a new world. To keep the old one when its save is gone, restore a backup first
- Everything else stops with an error (`first_start_needed`) while the save is missing: scheduled restarts, updates, mod changes, a restart after a crash, and an API token. A running server keeps running then. To update a server without its save, stop it, update it, then choose **Start**

### Accept the license of a game

Some games have a license agreement, Steam games too. The create wizard asks for it, and Gameweaver never accepts it for you

A server from before the question existed shows a warning at the top of its page:

1. Open the link and read the license
2. Choose **I accept the license agreement**. You need the permission to change the server. Gameweaver records who accepted and when

Until then:

- A running server keeps running, and its host still starts it again after a crash or a reboot
- **Start**, **Restart**, **Update** and an install are refused, also from a schedule. A refused restart does not stop the server

## Share the address

The header shows the address players connect to, with a copy button. Steam games also have a Steam connect link

## Update or roll back the game

1. Choose **Update available** in the header, or **Update** under **Game files** on the **Overview** tab
2. Choose whether to take a backup first and, for Steam games, to verify the game files
3. Confirm. A running server is stopped for the update

To undo the last update of a manual game, stop the server and choose **Roll back** on the **Overview** tab. Changed files are [kept](manual-games.md#install-update-and-roll-back-on-a-host). Steam games and a game that was never updated cannot be rolled back

## Change settings

1. Choose **Edit** in the header. The **Config** tab opens
2. Change the name, player limit, memory, privacy or game settings
3. Choose **Save**, or **Cancel** to discard

Each game setting shows where its value comes from: **Default**, **Shared** or **Override**. See [profiles](profiles.md). Some changes apply after the next restart

![Config tab with the game's settings](../images/screenshots/user-server-config.png)

Some games take only certain characters or a shorter text as server name or password. The field says so and shows an error while you type. A name from before such a rule stays until you change it

Player and memory limits exist only for games that use them. A memory limit above the host's memory is refused

## Change a password

1. Open the **Config** tab
2. Under **Passwords**, enter a new join, admin or RCON password, or choose **Clear**

A password has 1 to 128 characters and does not start with `-` or `@`. A password that somebody entered is never shown

Gameweaver generates the RCON password of a new server, and an admin or join password if the game cannot start safely without one. Choose **Show** next to a generated password to read it. You need the `server.edit` permission

### When the game needs a password

Some games are open to everybody, or do not finish their first start, without a password. The page of such a server says what is missing, and **Start**, **Restart** and updates of a running server are refused (`value_required`). Enter a password on the **Config** tab, or choose **Generate and save**

This can happen to an existing server after an update of the game's profile. The server keeps running, and Gameweaver never sets a password by itself

### When the game needs a value only you know

Some games ask for something that Gameweaver cannot know, such as the address of the host or your player ID. The [create wizard](first-game-server.md) asks for it in the step **Profile and settings**. Later you find it under **Game options** on the **Config** tab. It is not secret, so everybody who can open the server sees it

When an update of the game's profile starts to need such a value, a running server keeps running. **Start**, **Restart**, **Install** and updates are refused (`value_required`) until you enter it

## Enter a game token

Some games need a token from the company that makes them, for example to show your server in the server list. For such a game, the wizard and the **Config** tab have the field **Game token**, or the name that the company uses for it, with a link to the page where you get one

Gameweaver stores the token encrypted and never shows it again. If a token expires, enter a new one and restart the server

## Ports and firewall

On the **Overview** tab, under **Ports**:

- Change a port and choose **Save ports**. A running server uses it after its next restart
- Choose **Test ports** to compare the ports with what the host holds and to get firewall commands

Gameweaver never changes a firewall, so run those commands yourself. Open the same ports on your router if players connect from the internet

Ports come from the host's [port ranges](hosts.md#set-port-ranges). A host without ranges gives its servers no ports

## Metrics and logs

- **Metrics** - CPU, memory, players and, on Linux hosts, network use
- **Logs** - pick a log, choose **Refresh** for new lines or **Download full log**

A CPU value of 100 means one full core, so a game using three cores shows about 300. Players show only when the game reports them. History is kept for 14 days (setting **Game server metric history (days)**)

![Metrics tab with charts for CPU, memory and players](../images/screenshots/user-server-metrics.png)

## Favorite and watch

- Open the menu in the header and choose **Add to favorites**. Favorites show on the dashboard
- Choose **Watch** to get notified when the server crashes or a backup fails. Owners are always notified. See [notifications](notifications.md)

## Give other people access

Open the **Permissions** tab, choose a role or person and a level, then choose **Add grant**. See [permissions](permissions.md#share-a-host-server-or-profile)

A private server is listed only for its owner, admins and people with a grant on the server or its host

## Transfer ownership

1. Open the menu in the header and choose **Transfer ownership**
2. Pick the new owner and choose **Transfer**

The new owner gets the Admin level on the server and you lose yours. Only the owner or an admin can do this

If someone else transfers the server at the same moment, one transfer is refused and nothing of it is kept. Reload the page to see the owner

## Delete a server

1. Open the menu in the header and choose **Delete server**
2. Type the server name
3. Tick the box only if you also want to delete its backups
4. Confirm

The server is stopped and its files are removed from the host. This cannot be undone. Backups stay unless you ticked the box

If the deletion fails, the server stays and shows the reason. Choose **Repair permissions** on the **Files** tab if files could not be removed, then delete again. A server on a disabled host is removed from Gameweaver only

## Server states

| State | Meaning |
| --- | --- |
| `installing`, `updating` | Game files are being written |
| `starting` | The game runs but is not ready. `stalled` means it is taking longer than expected |
| `running` | Ready for players. `unresponsive` means it stopped answering queries. `degraded` means a helper process is down |
| `stopping`, `stopped` | Shutting down, or not running |
| `crashed` | The game ended without being asked to |
| `failed` | It could not start, or crashed too often |

A server that was left running starts again after a host reboot

## Crashes and restarts

A crashed server is restarted after 5 seconds, then after longer waits of up to 5 minutes. After 5 restarts within 10 minutes it stays crashed. Start or restart it to try again

The host keeps servers running on its own, also while it cannot reach the Gameweaver server. Restarting or updating Woven does not restart your games. Starts and stops you request while a host is offline apply when it reconnects

## Servers that need setup

Some games, often new from Steam, install but cannot start because nobody has said which program to run. Someone who manages games reviews the suggestions on the game's default profile. See [install discovery](profiles.md#install-discovery)

## What you can do

Buttons you may not use are hidden. Each action needs a permission on the server:

| Action | Permission |
| --- | --- |
| Start | `server.start` |
| Stop, kill | `server.stop` |
| Restart | `server.start` and `server.stop` |
| Edit, ports, passwords, install, update, roll back | `server.edit` |
| Delete | `server.delete` |

## API

Send `POST /api/v1/servers` with `name`, `host_id`, `game_id` and optionally `shared_profile_id`, `is_private`, `eula_accepted`, `max_players`, `memory_min_mb`, `memory_max_mb`, `password`, `admin_password`, `rcon_password`, `game_token` and `variables` (the values a game asks for, by name). Add an `Idempotency-Key` header to make a retry safe: a repeat within 10 minutes creates nothing new. `GET /api/v1/servers/create-options?game_id=<id>&host_id=<id>` (and `shared_profile_id`) shows where a game can be created and why not

Actions answer `202` with an `activity_id`. See [activity](activity.md)

| Action | Route |
| --- | --- |
| Install, update, roll back | `POST /api/v1/servers/<id>/install`, `.../update` (`?validate=true` checks files), `.../rollback` |
| Start, stop, restart, kill | `POST .../start`, `.../stop`, `.../restart`, `.../kill` |
| List and read | `GET /api/v1/servers` (`filter[game_id]`, `filter[host_id]`, `filter[state]`, `filter[owned]`, `filter[favorite]`, `q`), `GET /api/v1/servers/<id>` |
| Change | `PATCH /api/v1/servers/<id>`: `name`, `shared_profile_id`, `override`, `is_private`, `eula_accepted` and the limits |
| Passwords | `PUT .../secrets/<kind>` with `{"value": "..."}`; `null` clears, `{"value": null, "generate": true}` generates one. `POST .../secrets/<kind>/reveal` shows a generated one and needs a browser session |
| Effective configuration | `GET .../effective-config` |
| Ports | `PATCH .../ports` with `{"ports": {"game": 27020}, "expected_version": 3}`; `POST .../reachability` |
| Metrics | `GET .../metrics?range=5m`, `1h`, `24h` or `7d` |
| Logs | `GET .../logs`, `.../logs/download?key=<key>` (add `&tail=<n>` for the last lines) |
| Favorite, watch | `POST` or `DELETE .../favorite`; `GET`, `PUT` or `DELETE .../watch` |
| Owner | `POST .../owner` with `{"user_id": "..."}` |
| Delete | `DELETE /api/v1/servers/<id>`, with `?delete_backups=true` to remove backups too |

A `PATCH` needs the version you read, as `If-Match` or `expected_version`. Without it the answer is `428`; if the server changed since, `412 version_conflict`. With `ports.reachability_probe` on, the port test also probes the host's public addresses

Back to the [user guide](README.md)
