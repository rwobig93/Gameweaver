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

The same list is meant to be added to the page's `img-src` rule so the browser may load those hosts. When a game has no image, or the link cannot be loaded, the interface shows the default image.

## Find games

The list supports a search (name or slug), sorting, and these filters:

- Source: `steam` or `manual`.
- Operating system: `windows` or `linux`.
- Has servers: `true` or `false`.

## Remove a game

A game that servers still use cannot be removed; the request is refused with a conflict. Delete or move those servers first. Removing a game also removes its version history.

See also: [permissions](permissions.md), [game-servers](game-servers.md).
