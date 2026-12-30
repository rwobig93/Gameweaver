# Mods

Audience: people who run game servers

Add mods from the Steam Workshop, or from files uploaded to the game. Removing a mod removes exactly the files it placed

> Mods run inside the game with the same rights as the game. Only install mods you trust

## Install a Workshop mod

1. Open the server's **Mods** tab
2. Under **Add a mod**, enter the **Steam Workshop item id or link**
3. Choose **Install mod**

A running server restarts. You need `server.files.write`. Only public items that download without a Steam account can be installed

## Manage mods

| To | Do this |
| --- | --- |
| Update one or all | Look for **Update available**, then choose **Update all** |
| Turn a mod off for updates | Use its **Enabled** switch. The mod stays installed |
| Remove a mod | Choose **Remove** |

Gameweaver looks for new versions every hour and notifies the server's owner. Nothing updates by itself

If a mod fails, its row shows why. A mod never overwrites a file it did not place (`mod_path_conflict`)

## Install a mod from a file

This needs the API. Upload the file to the game first (see [manual games](manual-games.md#add-a-game-and-upload-a-file)), then send its id. Zip, tar, tar.gz and tar.xz files are unpacked

## Which games take mods

Games whose definition names a mod folder. Others answer `mods_not_supported`. To add mod support to a game definition, see [game definitions](../dev/game-definitions.md)

## API

| What | Route |
| --- | --- |
| List | `GET /api/v1/servers/<id>/mods` |
| Add | `POST /api/v1/servers/<id>/mods` with `{"workshop": "<id or link>"}` or `{"file_id": "<id>"}` |
| Enable or order | `PATCH /api/v1/servers/<id>/mods/<mod_id>` with `enabled` or `load_order` |
| Update all | `POST /api/v1/servers/<id>/mods/update` |
| Remove | `DELETE /api/v1/servers/<id>/mods/<mod_id>` |

Listing needs `server.view`. Everything else needs `server.files.write`

Back to the [user guide](README.md)
