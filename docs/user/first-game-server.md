# Create your first game server

Audience: people who run game servers

The create wizard takes you from a game to an installed server in five steps

## Before you start

- A host that is online and runs the game's operating system. See [hosts](hosts.md)
- The `server.create` permission on that host. See [permissions](permissions.md)
- A game in the catalogue. See [games](games.md)

## Create the server

Open **Servers** and choose **New server**, or **Create a server** on an empty dashboard

1. **Game** - search and pick one. Each entry shows the operating systems its server runs on, so pick the one for your host, such as **Killing Floor (Linux)**
2. **Host** - pick one. A host that cannot take the game is greyed out with the reason, for example that the game does not run on its operating system. When no host can be chosen, the step says what to do
3. **Profile and settings** - keep the game default or pick a shared profile. Set player limit and memory if the game asks. Less common settings are under **Advanced**
4. **Credentials and ports** - enter the server name and passwords, choose whether it is private, and let Gameweaver assign ports or choose them yourself
5. **Review** - check the summary, use **Edit** to change a step, accept the licence agreement if the game has one, then choose **Create** or **Create and start**

![Create server, step 1: choose a game](../images/screenshots/wizard-game.png)

![Create server, step 5: review](../images/screenshots/wizard-review.png)

The server page opens. Follow the install on its **Activity** tab

![Server overview after creation](../images/screenshots/server-overview.png)

The wizard keeps your choices if you refresh the page, but not passwords. Enter those again

## Walkthrough: a Minecraft Java server

Minecraft is a [manual game](manual-games.md) that Gameweaver ships but does not add until you ask

1. [Install Java](manual-games.md#install-java) on the host
2. [Add Minecraft Java](manual-games.md#example-minecraft-java-edition) to the catalogue
3. Fetch the server file: open **Admin > Jobs** and choose **Run now** on **Manual game version check**
4. Open **Games**, **Minecraft Java Edition**, **Manage version files**. One file shows **Current**
5. Create the server with the wizard. Set the player limit and memory
6. On the review step, read the [Minecraft EULA](https://www.minecraft.net/en-us/eula) and tick the box. Gameweaver never accepts it for you
7. Choose **Create and start**
8. Open the **Console** tab. The server is ready when it prints `Done (`
9. Connect with the address in the server header. If players cannot connect, use **Test ports** on the **Overview** tab

If a step fails, see [manual games](manual-games.md#when-an-install-fails) and [troubleshooting](troubleshooting.md)

Back to the [user guide](README.md)
