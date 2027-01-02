# Game catalog

Audience: people who add and manage games

The catalog lists every game you can create servers for. Reading it needs `game.view`. Adding, changing and removing games needs `game.manage`

## Find a game

1. Open **Games**
2. Search, or filter by **Source**, **System** or **Servers**

Switch between **Grid** and **Table** with the view buttons. **Show names** puts each game's name on its poster. The search and filters are part of the address, so you can share a view

![Games page with six games and the systems each runs on](../images/screenshots/admin-games.png)

## Add a game

Pick the way that fits:

| You want | Do this |
| --- | --- |
| Many Steam games | Turn on the [Steam sync](#steam-sync) |
| A game of the public catalog | Choose [**Add from catalog**](#add-from-the-catalog) |
| One Steam or manual game | Choose **Create game** |
| A game from another Gameweaver | Choose **Import** |
| Minecraft Java | [Add it from the catalog](manual-games.md#example-minecraft-java-edition) |

To create a game:

1. Open **Games** and choose **Create game**
2. Enter the **Name** and pick the **Source**. You cannot change the source later
3. For Steam, enter the **Dedicated server app id**. The **Steam app id** of the game is optional
4. Choose the operating systems the server runs on, at least one
5. Fill in the rest and choose **Create**

A manual game gets its files on its page. See [manual games](manual-games.md)

## Add from the catalog

1. Open **Games** and choose **Add from catalog**
2. Search, or filter by operating system
3. Choose **Add**. **Already added** marks the games you have

The game follows its catalog entry. **Untested** means [nobody has recorded a test of it](catalog.md#what-untested-means). A game with a license shows a link to it; you [accept it for each server](game-servers.md#accept-the-license-of-a-game)

## Import a game

1. Choose **Import** and pick the file
2. Check what is new, changed, unchanged or rejected. Nothing is written yet
3. Choose **Apply import**

**Export CSV** downloads the list as a spreadsheet

## Change a game

1. Open the game
2. Choose **Edit game**, change what you need and choose **Save**

The **Game catalog** section says whether the game follows the catalog, with [link and unlink](catalog.md#link-and-unlink-a-game)

The page also has **Profiles of this game**, **Export game**, and **Cost of one server** when [currency](currency.md) is on

### Operating systems

Tiles, lists and the page of a game show the systems its servers run on. **No system set** means an old entry names none: open it and choose **Edit game** to set one

A server can only be placed on a host whose operating system its game supports. A system cannot be taken from a game while one of its servers is on a host that runs it. This also holds for imports and the upstream catalog

## Remove a game

1. Open the game
2. Under **Danger zone**, choose **Delete game** and type the name

A game with servers cannot be deleted. Its versions, files and profiles go with it

A deleted game stays away: the catalog, the [Steam sync](#steam-sync) and an [upstream catalog](#follow-an-upstream-catalog) do not add it again. To have it back, add or import it by hand, or choose [**Add all** with **Include removed games**](catalog.md#add-all-games-at-once)

## Images

Each game has a cover (the tall picture on tiles) and a header (the wide picture on its page)

- A game with a Steam app id shows the cover and header of its Steam store page by default. A game with only a server app id uses the game Steam names as its parent, when there is one
- The Gameweaver server keeps its own copy of each image, made smaller when needed. Browsers never contact Steam for images
- A game without an image shows a default picture

### Use your own image

1. Open the game and choose **Edit game**
2. Upload a file with **Upload image**, or enter an `https` link
3. Choose **Save**

- PNG, JPEG or WebP, at most 8 MiB, 8192 pixels per side and 16 megapixels. Of an animated picture only the first frame is kept
- A cover is stored at most 600 pixels wide, a header at most 920. Location and camera data is removed
- Each image is either a file or a link. Setting one replaces the other
- A link must point at a host listed in **Allowed image hosts**. A private host also needs an entry in **Allowed private hosts**
- If a link cannot be fetched, it is saved with a warning and the default stays. The server tries again on later days
- Sync and imports never replace or remove your image
- An export carries your links, not uploaded files
- `gw-server backup` includes uploaded files

To go back to the Steam image, choose **Use the Steam image**. A game without one shows the default picture

### Control image downloads

- **Steam images enabled** (setting `steam.images_enabled`, on by default): off stops all requests for default images and for the [texts of games](catalog.md#texts-from-steam), and keeps what is stored. Turn it off on a server without internet access. If you leave it on, one line a day in the server log is the only sign
- The **Game images and texts** job (`games.images`) runs every day, after a sync, an import or an added game, and when the server starts. It checks a copy again after 30 days
- Downloaded copies take at most 512 MiB. After that no more are added; games with servers come first. Uploaded files do not count
- `gw-server backup` does not include downloaded copies. The server fetches them again after a restore
- An upgrade removes the image links that an earlier Steam sync stored, because those images are now the default

The server stores the images and the game details it reads from Steam. Gameweaver is not endorsed by or affiliated with Valve

## Steam sync

The sync adds the dedicated servers on Steam that the [game catalog](#the-game-catalog) lists, one entry for each server. It is off by default and needs no Steam account or key

1. Open **Admin > Settings** and turn on **Daily Steam sync**
2. To run it now, open **Admin > Jobs** and choose **Run now** on **Steam sync**

It then runs once a day. A Steam game page also has **Sync Steam catalog** for accounts with `game.manage`, which opens the new run. **Sync progress** or **Last sync run** beside it opens the newest run. The first run can take half an hour

- The [run page](jobs.md#see-what-a-job-did) shows the progress and the log, how many games were added, or why the run failed. A failed run keeps the games it added, and the next run continues
- New games arrive with the game catalog and with Gameweaver updates. To have one sooner, [add it yourself](#add-a-game)
- A game with separate servers for Windows and Linux gets two entries, such as **Killing Floor (Linux)** and **Killing Floor (Windows)**
- The list says which systems a server supports
- Entries already in the catalog stay as they are. Only one without any system gets those of the list
- Some servers, such as DayZ, need a Steam account that owns the game. See [Steam accounts](steam.md#use-a-steam-account)
- A new game follows its catalog entry when there is one. Any other gets an empty `default` profile. See [install discovery](profiles.md#install-discovery)
- The sync stores the description, images, developers, publishers, genres and version number

To leave out entries, add words to **Excluded name patterns** (empty by default). An entry is left out when its name, the game's name or the server's name contains one of them

The sync reads from `store.steampowered.com` and `api.steamcmd.net`, a third-party service not run by Valve. It sends app ids, no account data. Also without the sync, the default images need `api.steampowered.com` and Steam's image hosts, and the [texts of catalog games](catalog.md#texts-from-steam) need `store.steampowered.com`

### Why a game is missing

`GET /api/v1/catalog/steam/failures` lists games that Steam gave no answer about. The next run tries them again; after 3 failures they wait a week. `DELETE /api/v1/catalog/steam/failures/<app id>` makes the next sync look again

## Check for new versions

Steam games with a server are checked every 15 minutes, and owners are notified of an update. Choose **Check now** on the game page to check at once. Manual games are checked hourly, also only with a server. See [version checks](manual-games.md#check-a-url-for-new-versions)

## The game catalog

Gameweaver gets game definitions from the signed public [game catalog](catalog.md) once a day. Until the first check, the definitions of your release are used. See the catalog page for [updates](catalog.md#updates), [offline use](catalog.md#use-gameweaver-without-internet-access) and [your own catalog](catalog.md#use-your-own-catalog)

## Sharing catalogs

One Gameweaver can run the Steam sync and feed others. A shared bundle holds game details and default profiles, not servers, hosts, files or secrets. Of a game that follows a catalog it has the texts of the catalog and those you wrote, not the ones from Steam

To let others read yours without an account, turn on **Public catalog export**. Imports keep your own images, leave games alone that follow a catalog and, unless you may manage settings, remove extra launch arguments

### Follow an upstream catalog

1. Open **Admin > Settings**
2. Set **Upstream catalog URL** (`https` only). It is imported daily
3. To check signatures, set **Upstream catalog public key**, a minisign key. A bad signature imports nothing and notifies admins

The import adds new games and updates the ones it finds here, by the Steam app ID or the short name. From then on they follow the upstream and their default profile is read only. Games that follow the catalog, and games you unlinked, stay as they are. Texts you wrote stay, and [texts from Steam](catalog.md#texts-from-steam) apply to these games too

When the upstream moves the saves or other files of a game that has servers here, its new default profile is held back and admins are notified. It is taken once the game has no servers. To use it anyway, unlink the game and import it from a file

An upstream with a newer version of Gameweaver can send games that yours refuses. Games with a license need version 0.3.0. Update the followers first

A private upstream host must be in **Allowed private hosts**

## API

| Route | Needs | Does |
| --- | --- | --- |
| `GET /api/v1/catalog/changes?since=<time>` | `game.view` | Games changed since a time (default 26 hours) |
| `GET /api/v1/catalog/export?games=<slug>,<slug>` | `game.view` | The catalog, or up to 200 named games |
| `POST /api/v1/catalog/import` | `game.manage` | Import a bundle, JSON or gzip; `?dry_run=true` only reports. `warnings` names files that a new profile moves away from |
| `POST /api/v1/catalog/builtins/add-all` | `game.manage` | Add every missing game of the game catalog; `include_removed` also brings back deleted ones |
| `GET /api/v1/catalog/status` | `settings.manage` | How the last sync of the game catalog went, and which copy is in use |
| `GET /api/v1/catalog/updates` | `game.manage` | Updates that wait, with the reason and the servers |
| `POST /api/v1/games/<id>/catalog-update` | `game.manage` | Accept an update that changes paths; takes its `digest` |
| `POST /api/v1/catalog/steam/sync` | `game.manage` | Start a sync |
| `POST /api/v1/catalog/steam/check/<game id>` | `game.manage` | Check one game now |

A game matches an existing one by its dedicated server app id. Without one it matches by slug, then by Steam app id when only one game has it. Version history is never imported. An upload is limited by **Largest catalog import (bytes)** (default 16 MiB, also after unpacking)

Back to the [user guide](README.md)
