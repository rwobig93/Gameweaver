# Create your first game server

Audience: people who install and run Gameweaver

The create-server wizard takes you from a game to a running install in five steps. Open it from the dashboard or at `/servers/new`

## Before you start

- A host that is online, enabled and runs the game's operating system. See [hosts](hosts.md)
- The `server.create` permission on that host. See [permissions](permissions.md)
- A game in the catalogue. See [games](games.md)

## The steps

1. Game: search the list and pick one. The badges show the operating systems the game supports
2. Host: pick the host. A host that cannot take the game stays in the list, disabled, with the reason: you may not create servers there, it is disabled, offline or reports no operating system yet, the game does not run on its operating system, or it has no free ports
3. Profile and settings: pick a shared profile to inherit or keep the game default. Games that use a player limit or memory settings ask for them here. Less common settings sit under Advanced
4. Credentials and ports: name the server (the generate button suggests one), set the join, admin and RCON passwords (each has a generate button and a show toggle), choose Private, and let Gameweaver assign free ports or type your own. The ports section shows the ports the server would get on the host
5. Review: check the summary, use Edit to change a step, and accept the end user licence agreement if the game has one. Choose Create, or Create and start to start the server once the install finishes

Use Back or the step list to return to a step you already passed. Errors show next to the field when you leave it and again when you choose Next. The first invalid field gets focus

![Create server, step 1: choose a game](../images/screenshots/wizard-game.png)

![Create server, step 5: review](../images/screenshots/wizard-review.png)

## After you create the server

You land on the server page with the Activity tab open, where the install shows its progress. Follow it under [activity](activity.md)

![Server overview after creation](../images/screenshots/server-overview.png)

Choosing Create twice (a double click or a retry after a lost connection) creates one server: each attempt carries an idempotency key, and the server answers a repeat within 10 minutes with the first result

## Walkthrough: a Minecraft Java server

This walkthrough creates a Minecraft Java Edition server on a host you already enrolled. Minecraft is a manual game: Gameweaver ships its definition but does not add it until you ask, and it needs Java on the host

1. Install Java on the host, as described under [before you install](manual-games.md#before-you-install) in the manual games guide. Check it with `java -version` on the host
2. Add the game. Adding built-in games is an API call that needs `game.manage`; use an [API token](api.md) and replace the address and token:

   ```bash
   curl -X POST "https://gameweaver.example.com/api/v1/catalogue/builtins/minecraft-java" \
     -H "Authorization: Bearer <token>"
   ```

   The answer is the new game with its default profile and an enabled version check. A `409` means the game is already in the catalogue
3. Fetch the server file. Open **Admin > Jobs** and choose **Run now** on `manual.version_check`, or wait up to an hour. Open **Games**, then **Minecraft Java Edition**, then **Manage version files**: one file shows the **Current** badge. Without a current file, creating a server fails with `no_game_file`. See [manual games](manual-games.md#check-for-new-versions-from-a-url)
4. Open **Servers**, then create a server. Pick the game and the host in the wizard, give the player limit and memory under Profile and settings, and let Gameweaver assign the port
5. On the review step, read the Minecraft EULA at <https://www.minecraft.net/en-us/eula> and tick the licence box. Gameweaver never accepts it for you, and Minecraft exits at start while `eula.txt` says `eula=false`
6. Choose **Create and start**. The Activity tab shows the install and the start
7. Open the Console tab. The server is ready when the console prints `Done (` and the state reads `running`
8. Connect from Minecraft with the host's address and the server's port, shown in the server header. Open the port in the host's firewall if players cannot connect; the port test on the Overview tab lists the commands

If a step fails, see [manual games](manual-games.md#install-update-and-roll-back-on-a-host) for the install errors and [troubleshooting](troubleshooting.md).

## Drafts and passwords

The wizard keeps your choices in the browser session so a refresh returns you to the same step. Passwords are never stored: after a refresh, enter them again. The draft is removed after the server is created or when you close the tab

## Manual ports

Manual ports must lie in the host's port ranges, at or above 1024, and be free on the host. The server checks them again. If the ports cannot be set after the server was created, the server keeps the ports it was assigned and a message says so. Change them later under the server's ports settings. See [game servers](game-servers.md#ports-and-firewall)
