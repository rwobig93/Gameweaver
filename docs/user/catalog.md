# Game catalog

Audience: people who host game servers

The game catalog is a public collection of ready-made settings for game servers: which files a server has, how it starts and stops, which ports it needs and which settings you can change. Gameweaver reads it, so you do not have to work these out yourself

**Catalog entries are [untested](#what-untested-means).** Some settings may be wrong

## From a game to a running server

You need a [host](hosts.md) that is online, the `game.manage` permission to add a game and the `server.create` permission to create a server

1. Open **Games** and search for your game. If it is there, go to step 4. The games of the catalog [are added by themselves](#games-are-added-by-themselves)
2. If it is not there, choose **Add from catalog**, search and choose **Add**
3. Not in the catalog either? See [a game that is not in the catalog](#a-game-that-is-not-in-the-catalog)
4. Open **Servers**, choose **New server** and follow [create your first game server](first-game-server.md)
5. Open the server's **Console** tab and wait until the server is ready

A game with a license shows a link to it. You accept it for each server, and Gameweaver never accepts it for you, see [accept the license](game-servers.md#accept-the-license-of-a-game). Java games need Java on the host, see [install Java](manual-games.md#install-java)

### A game that is not in the catalog

- A Steam game: choose **Create game** with source **Steam** and the app id of its dedicated server, or turn on the [Steam sync](games.md#steam-sync). If the server then cannot start, [install discovery](profiles.md#install-discovery) suggests which program to run
- Any other game: see [manual games](manual-games.md)
- To ask for it, [open an issue](https://github.com/rwobig93/Gameweaver/issues/new/choose)

## Games are added by themselves

Gameweaver adds every game of the catalog that you do not have, at its first start and with each daily check. Admins get one notice that names the new games

- A game on the **Games** page costs nothing: Gameweaver checks for versions of a game and downloads its files only once the game has a server. Only the pictures and [texts](#texts-from-steam) of Steam games are fetched
- No license is accepted for you
- Games you made or changed stay as they are. When one of them has the Steam app id of a server in the catalog, or the same short name, no second game is added. The same goes for a game you [unlinked](#link-and-unlink-a-game), also when you gave it another short name
- A game you [delete](games.md#remove-a-game) stays away

To choose the games yourself, an Admin turns off **Add catalog games automatically** in **Admin > Settings**. To have it off from the first start, set `GW_SETTING__CATALOG__AUTO_ADD=false`, see [configuration](configuration.md)

### Add all games at once

**Add all** adds every missing game now, also while **Add catalog games automatically** is off. It needs `game.manage`

1. Open **Games**, choose **Add from catalog** and then **Add all**. The **Game catalog** section of **Admin > Settings** has the same button
2. To get games back that somebody deleted, select **Include removed games**
3. Choose **Add**. The page of the run opens and says which games were added, and why one was not

While a check of the catalog runs, the run waits for its end. If Gameweaver restarts during a run with **Include removed games**, choose **Add all** with that option again: the rest of the removed games is not added by itself

## Where your settings come from

A server's settings come from up to three layers. A later layer wins, one setting at a time

1. **Game default** - the catalog entry. It is read only, and catalog updates change it
2. **Shared profile** - optional changes of yours that several servers use
3. **Server override** - changes of yours for one server

An example with Minecraft. You make a shared profile **Family** that sets the message of the day, and on one server called `Creative` you set the player limit:

| Setting | Game default | Shared profile **Family** | Server `Creative` | `Creative` gets |
| --- | --- | --- | --- | --- |
| Message of the day | The server's name | `Family server` | not set | `Family server` |
| Player limit | The number you chose for the server | not set | `8` | `8` |
| RCON port | The port Gameweaver assigned | not set | not set | The assigned port |

A catalog update reaches `Creative` for every setting that neither **Family** nor the server sets. The catalog never writes to the shared profile or to the server's own settings. How to edit them is in [profiles](profiles.md)

## Texts from Steam

Two sources describe a game that follows the catalog and has a Steam app: its catalog entry and its Steam store page. By default the text of Steam shows. This is about the description, developers, publishers and genres. The name, the systems and everything a server needs always come from the catalog

An Admin chooses the source with **Texts of games** in the **Game catalog** section of **Admin > Settings**. A change shows within seconds

| Choice | What a game shows |
| --- | --- |
| **Steam first** (default) | The text of Steam. The text of the catalog shows until Steam answered, and where Steam has none |
| **Game catalog first** | The text of the catalog. The text of Steam shows where the entry has none |

- A text you write with **Edit game** stays, whatever the source says later. To get the text of the source back, empty the field and choose **Save**
- **Source of the texts** on the page of a game says where each text comes from
- A text you write that is the same as the one of a source counts as the text of that source
- Gameweaver asks Steam once per game, and again after 30 days. When Steam asks for fewer requests, the rest waits. Nothing is asked while [**Steam images enabled**](games.md#control-image-downloads) is off
- A game you unlinked or made yourself keeps its texts

### After the update to 0.5.0

Games that follow the catalog change to the text of Steam where they show the text of the catalog. Where a game shows another text, Gameweaver looks up in **Admin > Audit** whether somebody may have written it. If so, the text stays, also when this cannot be ruled out:

- The audit entries from the time the game was added are gone, by default after 365 days
- The game was added by hand, or somebody imported a file after it was added
- Somebody changed the game with version 0.1.0 or 0.2.0, which did not record what changed

To let such a game follow a source, empty the field and choose **Save**. To keep the texts of the catalog for all games, choose **Game catalog first**, or set `GW_SETTING__CATALOG__DETAILS_SOURCE=catalog` before the update

## Updates

Gameweaver checks the catalog once a day. To check now, choose **Sync now** in the **Game catalog** section of **Admin > Settings**, or **Run now** on **Game catalog sync** in **Admin > Jobs**. Both need the permission to manage jobs

- A running server is never restarted. A change reaches it at its next start. On a host with an older Woven, [a server needs an update](profiles.md#when-a-server-needs-an-update) instead
- A game is never removed by the catalog, also when its entry is gone
- A game that does not follow the catalog gets no updates

### When an update waits

An update is not applied when it would leave a server worse off. The game keeps what it has, admins are told once, and the **Games** page and the page of the game show **Catalog updates that were not applied**

| Reason | What you do |
| --- | --- |
| A server would get configuration problems | Change the profile that causes them. The next check tries again |
| A server needs a new port and its host has none free | Assign one or widen the port range. The next check tries again |
| Files such as saves would be looked for in another place, or the game would come from another Steam branch | Take a [backup](backups.md) of the servers and move the files on the host if the reason names another folder. Then choose **Accept the update of** that game. Gameweaver does not move files, and a game may not read the saves of another branch |
| This Gameweaver refuses the new version | Read the reason shown. It may need a newer Gameweaver |

### Status of the catalog

The **Game catalog** section of **Admin > Settings** shows the status, when it was last checked, where the copy in use comes from, errors and skipped games

| Status | Meaning |
| --- | --- |
| **Up to date** | The newest catalog is in use |
| **Not checked yet** | Wait for the daily check, or choose **Sync now** |
| **Nothing published yet** | The source has no catalog yet. The games of your release are used |
| **Older copy at the source** | The source is behind. Your newer copy stays in use |
| **Needs a newer Gameweaver** | [Update Gameweaver](updates.md) |
| **Failed** | No source answered with a usable catalog. The last copy stays in use |
| **Off** | Catalog updates are off |
| **Not set up**, **Waiting for confirmation** | Finish [your own catalog](#use-your-own-catalog) |

## Choose where the catalog comes from

In **Admin > Settings**, set **Game catalog source** and choose **Save changes**. Only an Admin can change it

| Source | What happens |
| --- | --- |
| **GitHub** (default) | The public catalog from GitHub. GitLab is used when GitHub gives nothing usable |
| **GitLab** | The public catalog from the project's GitLab. GitHub is used when GitLab gives nothing usable |
| **Custom** | [Your own catalog](#use-your-own-catalog) only |
| **Off** | Nothing is downloaded. Games keep the definitions they have |

The public catalog is signed. A copy whose signature or files do not match is not used

## Use Gameweaver without internet access

Your games keep working. Gameweaver uses the last catalog it downloaded, or the definitions that came with its release, whichever is newer. So an upgrade can bring newer definitions

Set **Game catalog source** to **Off** to stop the download attempts. With **Off**, no game is added or starts to follow the catalog by itself. You can still [add all games](#add-all-games-at-once) that came with your release and [link a game](#link-and-unlink-a-game) by hand. You can also serve a catalog yourself as a [custom source](#use-your-own-catalog)

Turn off [**Steam images enabled**](games.md#control-image-downloads) too, so that Gameweaver does not ask Steam for pictures and texts

## Use your own catalog

Whoever controls a catalog decides what your hosts run. Use only one you trust

1. In **Admin > Settings**, set **Game catalog source** to **Custom**
2. Set **Custom catalog address** to an `https` address: a GitHub or GitLab repository, or a `.tar.gz` archive with one top folder
3. For a repository, set **Custom catalog branch**. The default is `stable`
4. For a signed catalog, set **Custom catalog public key** to its minisign public key, and go to step 6
5. Without a key, choose **Use without a signature** and **Confirm**
6. Choose **Save changes**, then **Sync now**

A custom catalog replaces the public one while it is set: **Add from catalog** lists its games, and games that follow the catalog get its version of their entry. It has the same files as the [public catalog repository](https://gitlab.wobig.tech/applications/gameweaver-catalog). A signed one also has `index.json` and `index.json.minisig2`

A new address needs a new confirmation. A private host must be in **Allowed private hosts**

## Link and unlink a game

A game that follows the catalog gets its updates, and its default profile is read only. Open the game; the **Game catalog** section says which it is. Both actions need `game.manage`

To link a game:

1. Choose **Link to the catalog**. The button shows when the catalog has an entry for the game
2. Read what will change. Changes you made to the default profile move to a new shared profile named **Local changes**, which every server without a shared profile gets. Anything listed under **These changes are lost** cannot move
3. Choose **Link game**

To unlink, choose **Unlink from the catalog**. The default profile can be edited again, the game gets no more updates, and it is not linked again by itself

Gameweaver links by itself only games whose default profile and version check nobody edited

### Take over edited games

**Take over games with an edited default profile** in **Admin > Settings** is off by default. When on, the daily check also links games you edited, and their changes move to **Local changes** as above. Games you unlinked stay unlinked

Changes that cannot move, such as ports, are lost. Admins get one notice for each game that lists the first ten of them, and the entry `game.catalog_link` in **Admin > Audit** lists up to 200. To see them before anything changes, leave the setting off and link each game by hand

## What Untested means

**Untested** means that nobody has recorded running a server with that catalog entry. The entry was written from public documents, so a program name, port or setting may be wrong. The mark shows on the **Games** page, in **Add from catalog**, on the page of the game and in the create wizard

### Test a game

Test with a server whose data you can afford to lose

1. Open the game and create a server
2. Start it and check that the **Console** tab shows the server is ready
3. Connect with the game
4. Change a setting, restart and check that it applies
5. Change something in the world, stop and start the server, and check that it is still there
6. [Back up and restore](backups.md) the server

[Report the result](https://github.com/rwobig93/Gameweaver/issues/new/choose), also when everything worked. Name the game, the game version, the operating system of the host and the date. An entry loses the mark once someone adds that to the catalog, see [how to record a test](https://gitlab.wobig.tech/applications/gameweaver-catalog/-/blob/main/docs/testing.md)

To test a change to an entry before it is in the public catalog, put it in a copy of the catalog repository and use that as a [custom source](#use-your-own-catalog). **Import** does not read a catalog entry

Back to the [user guide](README.md)
