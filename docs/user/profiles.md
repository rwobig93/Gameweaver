# Profiles

Audience: people who tune how game servers are configured and started

A profile is a named set of settings for one game. A server combines up to three layers, and each later one changes only what it names

| Layer | What it is | Who changes it |
| --- | --- | --- |
| Game default | The full definition of the game's files, start steps and ports | `game.manage` |
| Shared profile | Optional changes that many servers can use | `profile.edit` on the profile |
| Server override | Changes for one server | Whoever may edit the server |

For example, the game default sets `Motd = Welcome`, a shared profile changes it to `Friendly server`, and one server overrides only its `Name`

## Create a shared profile

1. Open **Profiles** and choose **Create profile**
2. Enter a name, pick the game and choose **Create**

You own the new profile. Servers use it when you pick it in the [create wizard](first-game-server.md)

## Change settings

1. Open the profile
2. On the **Config** tab, search for a setting and change it
3. Choose **Save**

A badge shows where each value comes from: **Default**, **Shared** or **Override**. **Reset** removes your change so the value below applies again

If someone else saved in the meantime, you are asked to discard your changes and reload

![Profile editor with the settings of a game](../images/screenshots/admin-profile.png)

## Change start steps

The **Startup** tab lists the processes in start order

- On the default profile: drag a step, or use **Move up** and **Move down**. Add one with **Add launch step**
- On a shared profile: switch each step's options on or off

A game can have up to 4 steps per operating system. They stop in reverse order

## Edit files and JSON

The **Expert** tab of a default profile adds and removes managed files with **Add resource**, and has an editor for the whole document. Choose **Apply JSON to the draft**, then **Save**

## Import and export

On the **Import and export** tab:

- **Export profile** downloads it
- **Import a profile** reads a file. Nothing is written until you choose **Apply import**
- **Clone profile** makes a copy that you own
- **Delete profile** (under **Danger zone**) removes it. Move servers that use it first

Exports hold placeholders such as `{{gw.password}}`, never passwords. Check values you typed yourself: they are exported as written

To share a profile with people, see [permissions](permissions.md#share-a-host-server-or-profile)

## Install discovery

A game without a start step cannot start. After the first install, the host scans the server folder and suggests what to run. Nothing is run or added by the scan

1. Open the game's **default** profile (needs `game.manage`)
2. Find **Install discovery**. To scan again, pick a server and choose **Scan for suggestions**
3. Pick the **Start-up executable** and configuration files. Adjust the arguments
4. Choose **Review changes**, then **Add to default profile**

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
- Extra launch arguments and new resources in a shared profile need `settings.manage`

## API

| Call | Purpose |
| --- | --- |
| `GET`, `POST /api/v1/profiles` | List (`filter[game_id]`, `filter[kind]`, `q`) and create |
| `GET`, `PATCH`, `DELETE /api/v1/profiles/<id>` | Read, change (send the version as `If-Match` or `expected_version`) and delete |
| `POST /api/v1/profiles/<id>/clone` | Copy a shared profile |
| `POST /api/v1/profiles/preview` | Resolve layers without saving: `game_id`, optional `shared_profile_id` and `override` |
| `GET /api/v1/profiles/<id>/export`, `GET /api/v1/games/<id>/export` | Export a profile or a game |
| `GET /api/v1/games/export.csv` | Game list as CSV |
| `POST /api/v1/portable/import` | Import a profile, game, bundle or original export; `?dry_run=true` |
| `GET /api/v1/games/{id}/discovery`, `POST .../discovery/scan` | Discovery reports; then `.../{report_id}/preview`, `accept` or `dismiss` |

The format of profile documents is in [game definitions](../dev/game-definitions.md)

Back to the [user guide](README.md)
