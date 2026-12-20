# Mods

Audience: people who install and run Gameweaver

A game server can have mods from the Steam Workshop or from files uploaded to the game. Woven installs them on the server's host, keeps track of every file it placed, and removes exactly those files when you remove a mod

> Mods run inside the game server with the same rights as the game. Only install mods you trust

## Which games take mods

A game takes mods when its game definition has a `mods` section that names the mod directory:

```json
"resources": [
  { "key": "mods", "kind": "mod_path_root", "content": "ignore", "path_linux": "mods", "path_windows": "mods" }
],
"mods": { "mod_dir": "mods", "workshop_app_id": 107410, "file_layout": "folder" }
```

- `mod_dir` - the key of a `mod_path_root` resource; mods go below its path
- `workshop_app_id` - the Steam app whose Workshop items the game loads; leave it out for games without Workshop mods
- `file_layout` - `folder` (default) puts each mod in its own folder (the Workshop item id, or the file name without `.zip`, `.tar.gz`, `.tgz` or `.tar`); `flat` puts the files straight into the mod directory

Other games answer `409` `mods_not_supported`

## In the web interface

Open a server and choose the **Mods** tab. It lists each mod with its version, an **Update available** badge, an **Enabled** switch and a **Remove** button. **Update all** installs every pending update. Under **Install a mod**, enter a Steam Workshop item id or link and choose **Install mod**. Installing from an uploaded game file needs the API.

## Add a mod

`POST /api/v1/servers/<id>/mods` with one of:

- `{"workshop": "450814997"}` or `{"workshop": "https://steamcommunity.com/sharedfiles/filedetails/?id=450814997"}` - a public Workshop item. The link is only read for its id, never opened. Gameweaver asks the Steam Web API for the item's title and last update. Items that need a Steam account that owns the game cannot be installed yet
- `{"file_id": "<id>"}` - a file of the server's game (see [manual games](manual-games.md) for uploading files). The newest file with the same name is installed. Zip, tar and tar.gz files are unpacked; other files are copied as they are

The answer is `202` with the `activity_id` and the `mod_id`. The host stops the server, puts the mod in place and starts the server again when it should run. You need `server.files.write` on the server

Mod files are checked before they go anywhere:

- Uploaded files are checked against their SHA-256 after the download
- Archives are unpacked with the same protection as game installs: paths that leave the folder, links, special files and archives that unpack to far more than their size are refused
- A mod never overwrites a file it did not put there. If a file of the mod already exists, the install fails with `mod_path_conflict` and nothing changes

## See a server's mods

`GET /api/v1/servers/<id>/mods` lists the mods with `state` (`installing`, `installed`, `failed` or `uninstalling`), the `installed_version`, the `latest_version` known, `update_available` and `last_error` when the last activity failed. For Workshop items the version is the time of the item's last update. You need `server.view`

`PATCH /api/v1/servers/<id>/mods/<mod_id>` with `{"enabled": false}` or `{"load_order": 5}` stores whether a mod is enabled and in which order mods are listed (lowest first). A disabled mod stays installed but is left out of `POST /api/v1/servers/<id>/mods/update`

A Workshop download that fails reports `workshop_download_failed`; an item that only accounts owning it can download reports `workshop_needs_account` (Workshop items are downloaded anonymously)

## Updates

Gameweaver looks for newer versions every hour (job `mods.update_check`): Workshop items by their last update time, uploaded mods by a newer file with the same name. Owners of servers with an older version get a notification. Nothing updates by itself

`POST /api/v1/servers/<id>/mods/update` installs the newest version of every mod that has one, one activity per mod; the server is stopped for the update and started again when it should run. Files of the old version that the new version no longer has are removed

## Remove a mod

`DELETE /api/v1/servers/<id>/mods/<mod_id>` stops the server and removes the files the mod's installs placed, then the folders they created when they are empty. Files the game or you added in those folders stay. The mod is gone from the list when the activity succeeds; if it fails, the mod shows `failed` with the reason and you can try again

## Permissions

| Action | Needs |
| --- | --- |
| List mods and their update status | `server.view` |
| Add, update, enable, disable, reorder and remove mods | `server.files.write` |

People who cannot see the server get `404`
