# Game catalogue

Audience: people who add and manage the games a Gameweaver server can run.

The catalogue lists every game you can create servers for. Anyone with `game.view` can read it; adding, editing and removing games needs `game.manage`, which Admins hold.

## Steam and manual games

Each game has one source, chosen when you add it and never changed afterwards.

| Source | Use it for | Needs |
| --- | --- | --- |
| Steam | Dedicated servers that SteamCMD installs and updates | The Steam app id of the dedicated server |
| Manual | Anything else, such as a Minecraft server jar | Nothing beyond a name |

A manual game needs no Steam ids. A Steam game without a dedicated server app id is refused with a validation error. The Steam app id of the game itself is optional for both sources.

## What a game stores

- Name and a unique URL-safe slug. The slug is derived from the name when you do not give one; two games cannot share a slug.
- Description, store page link, and lists of developers, publishers and genres.
- Which operating systems have a build: Windows, Linux or both.
- The newest known version, when it was last checked, and the version history. Steam games are checked against Steam; manual games are checked from a URL or an uploaded file.
- Cover and header images, stored as URLs.

## Images

Images are links, not uploads. A link must use `https` and point at a host listed in the `ui.allowed_image_hosts` setting. The default list holds the Steam CDN hosts. Add the host of your own image source in the admin settings before using it in a game.

The page's `img-src` rule lists the same hosts (`https://<host>`), so the browser may load them; a change to the setting applies to the next response without a restart. When a game has no image, or the link cannot be loaded, the interface shows the default image.

## Find games

The list supports a search (name or slug), sorting, and these filters:

- Source: `steam` or `manual`.
- Operating system: `windows` or `linux`.
- Has servers: `true` or `false`.

## Games in the web interface

Open **Games** in the navigation. The page shows the catalogue as a poster grid; each card links to the game. Switch to the table with **Table**. **Show names** turns the name over each poster on or off, and both choices are remembered in your browser. The search box, the source, system and "with servers" filters, the sort order and the page are kept in the address, so a link to a filtered list opens the same view.

![Games grid](../images/screenshots/games-grid.png)

- **Create game** adds a game by hand. A manual game gets its files and version check on its page; Steam games are normally added by the Steam sync.
- **Import** reads an exported game, profile or catalogue document. The page first runs a dry run and lists what is new, changed, unchanged or turned down, with the reasons. Nothing is written until you choose **Apply import**.
- **Export CSV** downloads the games list as a spreadsheet file.

A game page shows the cover, the store link, the systems it supports, its versions with the current one marked, and the Steam description as sanitised text. Steam games have **Check now** and **Sync Steam catalogue**. Every game can be edited (**Edit game**: name, description, links and images; only the changed fields are sent), exported as a document or deleted (type the name to confirm); a game with servers cannot be deleted.

![Game detail](../images/screenshots/game-detail.png)

## Steam sync

The sync fills the catalogue with Steam games that have a dedicated server. It is off by default: turn on `steam.sync_enabled` in the admin settings to let the server contact Steam once a day at the daily job time. Without it the `steam.sync` job does nothing, and the manual start below is refused.

Only base games with a dedicated server appear in the catalogue. DLC, soundtracks, demos, tools, videos and hardware never do, and games without a dedicated server are not added.

What it does, in stages:

1. **Name match.** Lists every Steam app and picks the apps whose name contains one of the phrases in `steam.server_name_patterns` (default "dedicated server"). Each server app is paired with its base game by name: an exact name wins, otherwise a single candidate; several candidates are recorded as ambiguous and never guessed. Apps whose name carries a word of `steam.excluded_name_patterns` (default beta, test, demo, playtest, soundtrack, sdk, editor; developer builds are always excluded) never count as the base game and are excluded for good. A server of such a build is excluded too.
2. **Server info.** Reads the platforms and the public build of the server app. In `strict` mode (`steam.filter_mode`, the default) the server app must be a Steam tool app; `lenient` accepts any app with a matching name. A server app that is no tool is recorded as "no server". When the app info names its base game, that game is used instead of the name match; whether dedicated server apps carry this reference is unverified.
3. **Store type.** Asks the Steam store whether the base game has the type "game". DLC and other non-games are excluded for good on first sight.

Then it adds the game with its description, images, developers, publishers and genres, and an empty `default` profile that an admin fills in. Games already in the catalogue are left alone.

### Web API key

`steam.web_api_key` is optional and write-only: it is stored sealed, shown masked in the settings and never logged. With a key the sync reads Steam's games-only list (`IStoreService/GetAppList`), so only apps Steam itself calls games can be base games and the store type of far fewer apps is fetched. Without a key every candidate pairing is tested through the store. The key is also the fallback when the keyless app list that Valve marks as deprecated stops working: the sync then reads the keyed list of every app kind. If the keyed games list cannot be read the sync continues as if there were no key. Steam's documentation does not describe the shape of the answer of `IStoreService/GetAppList`; the reader expects the commonly seen `response.apps`, `have_more_results` and `last_appid` and refuses anything else.

Dedicated server apps are Steam tool apps and are not in the games-only list, so the server apps always come from the full app list.

### Sync report

Every run reports its counts in the job result and the server log: apps listed, games in the games-only list (zero without a key), apps skipped as excluded, server apps found, games imported, pairs already imported, apps excluded as non-games, server apps that are no dedicated server, unmatched and ambiguous server apps, errors, and for each stage how many pairs it kept and how many apps it turned down. Use it to see the effect of changing the filter settings.

### Failed and excluded apps

Apps that are not imported are listed under `GET /api/v1/catalogue/steam/failures`. A non-game is excluded at once and for good. A server app that is no dedicated server is excluded at once and looked at again after a week, as is any other app after three failures. Excluded apps are skipped before any detail request. `DELETE /api/v1/catalogue/steam/failures/<app id>` makes the next sync look at an app again.

A game without any server app is not recorded: it costs no request, and the sync notices a server app released later on its next run from the app list.

Start a sync by hand with `POST /api/v1/catalogue/steam/sync`.

### Not verified

- What the store search parameter `ndl=1` does is not documented; it is not used. `category1=998` (games only) is carried over through the games-only list, and `specials=1` and `maxprice=free` do not apply.
- Whether a dedicated server app's app info names its base game (`common.parent`) is unverified; the name match is the dependable path.
- The answer shape of `IStoreService/GetAppList` is undocumented, see above.

### Where the data comes from

| Data | Source |
| --- | --- |
| App list | `api.steampowered.com`, `ISteamApps/GetAppList/v2` (Valve marks it deprecated; it needs no key) |
| Games-only list, optional | `api.steampowered.com`, `IStoreService/GetAppList/v1` (needs the Web API key) |
| Description, images, genres, store type | `store.steampowered.com/api/appdetails` |
| Platforms and public build id | `api.steamcmd.net`, a third-party mirror of SteamCMD app info, not run by Valve |

The server sends the app ids it looks up to those hosts and, only for the games-only list, the Web API key; no account data is sent. It keeps to two requests per second and pauses for 60 to 300 seconds when Steam answers "too many requests". Texts from Steam are stored as plain text and shown escaped.

### Version checks

Every 15 minutes the `steam.version_check` job reads the public build id of each Steam game that has at least one server, and every successful check updates the time of the last check. A new build becomes the game's newest version, is added to its history, and the owners of the affected servers get an "Update available" notification. Manual games are never checked against Steam. `POST /api/v1/catalogue/steam/check/<game id>` checks one game now. Change the interval on the jobs page.

## Games without a start-up step

A game's default profile says how to start its server. A game without a start-up step (often a Steam game just added from the catalogue) can still get servers and installs; after the install, Gameweaver scans the server directory and suggests a start-up executable and configuration files. A person with `game.manage` reviews them and adds the ones to keep to the default profile. Nothing is added automatically and nothing found is run by the scan. See [install discovery](profiles.md#install-discovery).

## Remove a game

A game that servers still use cannot be removed; the request is refused with a conflict. Delete or move those servers first. Removing a game also removes its version history.

## Built-in games

Gameweaver ships definitions of some games, such as Minecraft Java Edition. They are not in the catalogue until you add them: `GET /api/v1/catalogue/builtins` (needs `game.view`) lists them with `added` telling whether a game with the same slug exists, and `POST /api/v1/catalogue/builtins/<id>` (needs `game.manage`) adds one with its default profile and version check. An unknown id answers `404`; a slug that is taken answers `409`. A licence the game names is never accepted for you; see [manual games](manual-games.md#example-minecraft-java-edition).

## Sharing catalogues

Instances can pass catalogue data to each other, so only one of them needs to sync Steam. The data travels as a catalogue bundle: JSON with `format` `gameweaver-catalogue` and `schema_version` 1, holding for each game its slug, name, source, Steam ids, metadata (description, platforms, images, store link, developers, publishers, genres) and default profile. A bundle holds no servers, hosts, files, version history or secrets.

| Route | Needs | Does |
| --- | --- | --- |
| `GET /api/v1/catalogue/changes?since=<time>` | `game.view` | Games created or changed since an RFC 3339 time (default: the last 26 hours); a change of the default profile counts |
| `GET /api/v1/catalogue/export?games=<slug>,<slug>` | `game.view` | The whole catalogue, or the named games (at most 200 slugs) |
| `POST /api/v1/catalogue/import` | `game.manage` | Imports a bundle, JSON or gzip; add `?dry_run=true` to only see what would happen |

Turn on `catalogue.public_export` (off by default, Admins only) to let anyone without an account read `changes` and `export`. Import never opens up.

### Import rules

- Every game is judged on its own with the rules of the games and profiles APIs, including the full check of its definition. An invalid game is rejected with its reasons and the others are still imported. A dry run shows the same result without writing: `new`, `updated`, `unchanged` and `rejected` with reasons.
- A game matches an existing one by slug or by Steam ids (the dedicated server app id; the game's own app id only for games without a server app). A bundle game that matches several games, or a game of another source, is rejected. A game matched by its Steam ids keeps the local slug.
- Imports change descriptive data and the default profile only. Version history and the latest version are never imported. Image links must be on an allowed image host, as for any game.
- Free-form extra launch arguments in an imported definition are removed unless you also hold `settings.manage`, and an import without that right never overwrites extra arguments an Admin set locally.
- The upload is limited by `catalogue.max_import_bytes` (default 16 MiB), which also applies after decompression; `http.body_limit_bytes` does not apply to this request. Send large bundles gzipped. A larger bundle is refused with `413`.

### Follow an upstream catalogue

Set `catalogue.upstream_url` (https only, Admins only) to the base URL of another instance's `/api/v1/catalogue` routes, or of a repository that serves the same files. The daily `catalogue.upstream` job fetches `<url>/changes?since=<last successful run>` and imports the games, never keeping extra launch arguments. The first run asks for everything. Leave the setting empty to turn it off. The URL may point at a private host only when that host is in `net.allowed_private_hosts`.

To check what the upstream sends, set `catalogue.upstream_minisign_pubkey` to a minisign public key, either a classic Ed25519 key or a minisign 2 SLH-DSA (post-quantum) key; the signature must be of the same kind as the key. The job then also fetches the detached signature of the response from `<url>/changes.minisig?since=<same time>`. When the signature does not verify, nothing is imported, the run fails and every Admin gets a notification. Without a key the bundle is trusted as far as the TLS connection. The server does not sign its own `changes` answers; a signed feed comes from a repository where the files are published and signed.

See also: [permissions](permissions.md), [game-servers](game-servers.md).
