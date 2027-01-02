# Profiles

Audience: people who tune how game servers are configured and started

A profile is a named set of settings for one game. A server combines up to three layers, and each later one changes only what it names

| Layer | What it is | Who changes it |
| --- | --- | --- |
| Game default | The full definition of the game's files, start steps and ports | `game.manage`; nobody while the game [follows the catalog](#games-that-follow-the-catalog) |
| Shared profile | Optional changes that many servers can use | `profile.edit` on the profile |
| Server override | Changes for one server | Whoever may edit the server |

For example, the game default sets `Motd = Welcome`, a shared profile changes it to `Friendly server`, and one server overrides only its `Name`

## Create a shared profile

1. Open **Profiles** and choose **Create profile**
2. Enter a name, pick the game and choose **Create**

You own the new profile. Servers use it when you pick it in the [create wizard](first-game-server.md)

## See which profiles are in use

The **Servers** column on **Profiles** shows how many servers use each profile, including servers you cannot see. A default profile counts every server of its game. Filter the list with **In use** or **Not in use**

With [Gamer Mode](themes.md#gamer-mode) on, profiles in use stand out in the list

## Change settings

1. Open the profile
2. On the **Config** tab, search for a setting and change it
3. Choose **Save**

A badge shows where each value comes from: **Default**, **Shared** or **Override**. **Reset** removes your change so the value below applies again

If someone else saved in the meantime, you are asked to discard your changes and reload

![Profile editor with the settings of a game](../images/screenshots/admin-profile.png)

## Choose the options of a game

Some games offer values of their own, for example the map. They are under **Game options** in the **Config** tab, on a shared profile and on a server

1. Select **Edit** on a server, or open a shared profile
2. Pick or enter the value
3. Save

**Reset to inherited** goes back to the value of the game or the shared profile. An option that says **May stay empty** is left out of the start while you leave it empty. A change applies when the server starts next

## Change start steps

The **Startup** tab lists the processes in start order

- On the default profile: drag a step, or use **Move up** and **Move down**. Add one with **Add launch step**
- On a shared profile: switch each step's options on or off

Some settings and options say **Left out while its password or limit is not set** or **Left out while its value is not set**. The game gets them only when the server has that value

A game can have up to 4 steps per operating system. They stop in reverse order

## Change how a server stops

Under **Stop** on the **Startup** tab:

| Field | What it does |
| --- | --- |
| **Stop method** | **Signal** asks the process to end. **Console command** and **RCON command** send **Stop command** first |
| **Stop signal** | The signal on Linux, SIGTERM or SIGINT (Ctrl+C) |
| **Stop time limit (seconds)** | How long the server gets before it is killed, 1 to 3600. Empty means 60 on a default profile, and the game's value on a shared one |

On a shared profile, **Reset stop method** returns to the game's method. Changing the method, command or signal there needs `settings.manage`; every editor of the profile can change the time limit

## Set the profile folder and Steam branch

Both are on the **Startup** tab of a default profile, per operating system:

- **Profile folder**: a folder inside the server folder that the game gets as its user profile, for games that keep saves or settings there
- **Steam branch**: the public branch to install from, for Steam games only. Empty installs the default branch. Installed servers move to it with their next update, and the game may not read the saves of another branch

See [game definitions](../dev/game-definitions.md#user-profile-of-the-game)

## Edit files and JSON

The **Expert** tab of a default profile adds and removes managed files with **Add resource**, and has an editor for the whole document. Choose **Apply JSON to the draft**, then **Save**

For changes the other tabs do not offer, such as another program, arguments or environment variables for one group of servers, edit the document of a shared profile. The format is in [game definitions](../dev/game-definitions.md#layering). These changes need `settings.manage`

## Games that follow the catalog

The default profile of a game that follows the catalog is read only: the catalog writes it. A catalog update changes a setting only on servers where neither the server nor its shared profile sets it

The default profile is marked **From the catalog** and offers these ways to change the game:

- **Change for one server**: change the setting on the server's **Config** tab. **Reset to inherited** drops the server's own value
- **Make a shared profile**: change it there and pick it on each server
- **Unlink on the game page**: the default profile can be edited again, and the game gets no more catalog updates

See [link and unlink a game](catalog.md#link-and-unlink-a-game), and [an example of the three layers](catalog.md#where-your-settings-come-from)

## Warnings

A profile page and the **Configuration** tab of a server list changes that do not do what they say, for example for a start step the game no longer has, or two settings of a file that stand in each other's way. Warnings do not stop a save or a start

## When a server needs an update

Another program, argument, environment variable, start step, file path, stop command, ready check or query reaches a server at its next start, together with everything else that changed. Until then the server keeps running with all of its previous settings, and its page says so

On a host with an older Woven a start is not enough, and the server keeps starting with its previous settings. [Update Woven](updates.md), or:

1. Stop the server
2. Choose **Update**
3. Start it

If the update fails or is canceled, the server cannot be started (`profile_update_needed`). Choose **Update** again

If the update is refused with `woven_too_old`, the game or your profile uses something that the Woven of the host does not know. Only an update of Woven helps. Until then the server starts with its previous settings, and changes of its settings, passwords and limits do not reach it either

Changing a path does not move the files that are at the old one

## Import and export

On the **Import and export** tab:

- **Export profile** downloads it
- **Import a profile** reads a file. Nothing is written until you choose **Apply import**
- **Clone profile** makes a copy that you own
- **Delete profile** (under **Danger zone**) removes it. Move servers that use it first. A default profile can be deleted only when its game has no servers

Exports hold placeholders such as `{{gw.password}}`, never passwords. Check values you typed yourself: they are exported as written

To share a profile with people, see [permissions](permissions.md#share-a-host-server-or-profile)

## Install discovery

A game without a start step cannot start. After the first install, the host scans the server folder and suggests what to run. Nothing is run or added by the scan

1. Open the game's **default** profile (needs `game.manage`)
2. Find **Install discovery**. To scan again, pick a server and choose **Scan for suggestions**
3. Pick the **Start-up executable** and configuration files. Adjust the arguments
4. Choose **Review changes**, then **Add to default profile**

For a game that follows the catalog, the suggestions go to the own profile of the scanned server

The report also names a start step whose program is not in the folder. The page of the scanned server then shows **A program is missing**: choose one of the found programs, then **Review change** and confirm (needs `game.manage`, and permission to edit the server for a game that follows a catalog)

**Dismiss** drops a report. Check the game's documentation for the arguments a dedicated server needs

## How changes reach the files

Only the settings your profiles name are changed. The rest of each file, including comments, stays

- A file that cannot be merged, such as broken JSON, is left untouched and the change fails with the reason
- A file with **Merge into the existing file** off is written from the profile alone
- Settings marked as needing a restart apply at the next restart

## Automatic cleanup

A shared profile with automatic cleanup allowed is removed once no server has used it and it has not changed for 30 days. Turn this off with **Delete unused shared profiles**

## Move from the original GameWeaver

1. Export the game from the original GameWeaver
2. Choose **Import** on the **Profiles** page, pick the file and read the report
3. Choose **Apply import**
4. Check ports, start and stop settings, which the original did not have
5. Choose **Mark as reviewed** on the profile

The conversion is a best effort. The report lists what was dropped or changed

## Limits

- A profile document is limited by **Largest profile file (bytes)**, 10 MiB by default
- In a shared or server profile, these need `settings.manage`: extra launch arguments, new resources, and any change of a program, arguments, environment variables, start steps, file paths, the stop command or what a backup includes
- Without it you can still change the rest of a profile that holds them, and you cannot give a server a shared profile that changes how it starts, or take one away
- Removing a file that the backup settings name needs `settings.manage` too

## API

| Call | Purpose |
| --- | --- |
| `GET`, `POST /api/v1/profiles` | List (`filter[game_id]`, `filter[kind]`, `filter[in_use]`, `q`; each entry has `server_count`) and create |
| `GET`, `PATCH`, `DELETE /api/v1/profiles/<id>` | Read, change (send the version as `If-Match` or `expected_version`) and delete |
| `POST /api/v1/profiles/<id>/clone` | Copy a shared profile |
| `POST /api/v1/profiles/preview` | Resolve layers without saving: `game_id`, optional `shared_profile_id` and `override` |
| `GET /api/v1/profiles/<id>/export`, `GET /api/v1/games/<id>/export` | Export a profile or a game |
| `GET /api/v1/games/export.csv` | Game list as CSV |
| `POST /api/v1/portable/import` | Import a profile, game, bundle or original export; `?dry_run=true` |
| `GET /api/v1/games/{id}/discovery`, `POST .../discovery/scan` | Discovery reports; then `.../{report_id}/preview`, `accept` or `dismiss` |
| `GET /api/v1/games/{id}/catalog-link/preview`, `POST` and `DELETE /api/v1/games/{id}/catalog-link` | See what linking a game to the catalog does, link it (`entry_id` and `default_version` from the preview) and unlink it |

The format of profile documents is in [game definitions](../dev/game-definitions.md)

Back to the [user guide](README.md)
