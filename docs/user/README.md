# User guide

Audience: people who install and run Gameweaver.

## Install

- With Docker - [install-server-docker](install-server-docker.md)
- On Linux - [install-server-linux](install-server-linux.md)
- On Windows - [install-server-windows](install-server-windows.md)
- Put the server behind a reverse proxy - [reverse-proxy](reverse-proxy.md)
- Install Woven on a game host - [install-woven](install-woven.md)
- Download and check release files - [download-and-verify](download-and-verify.md)

## First steps

- Create the first admin and sign in - [getting-started](getting-started.md)
- Find your way around the interface - [getting-around](getting-around.md)
- Create your first game server - [first-game-server](first-game-server.md)
- Find your game and its ready-made settings - [catalog](catalog.md)
- Choose a theme and motion setting - [themes](themes.md)

## Use

- Create, start, stop and delete game servers - [game-servers](game-servers.md)
- Read the console, send commands and manage files - [console-and-files](console-and-files.md)
- Restart, back up and update on a schedule - [schedules](schedules.md)
- Back up and restore game servers - [backups](backups.md)
- Install and remove mods - [mods](mods.md)
- Steam accounts, Steam Guard and install errors - [steam](steam.md)
- Follow and cancel activities - [activity](activity.md)
- Add, check, share and update hosts - [hosts](hosts.md)
- Add and find games, game images and the Steam sync - [games](games.md)
- Add non-Steam games such as Minecraft - [manual-games](manual-games.md)
- Change game settings with profiles - [profiles](profiles.md)
- Get notifications by email, webhook or Discord - [notifications](notifications.md)
- Charge tokens for creating servers - [currency](currency.md)

## Administer

- Admin pages, settings and banners - [admin](admin.md)
- Invite people, manage accounts and get back in - [accounts](accounts.md)
- Roles and sharing - [permissions](permissions.md)
- Second factor, IP rules and the Woven port - [security](security.md)
- Back up and rotate the encryption key - [secrets](secrets.md)
- What game servers can reach - [game-isolation](game-isolation.md)
- Set up email - [email](email.md)
- Sign in with an identity provider (SSO) - [sso](sso.md)
- Read the audit log - [audit](audit.md)
- Run and schedule background jobs - [jobs](jobs.md)
- Update and roll back Gameweaver and Woven - [updates](updates.md)
- Back up and recover the Gameweaver server - [backup-and-recovery](backup-and-recovery.md)
- Move to a newer PostgreSQL version - [upgrade-postgresql](upgrade-postgresql.md)

## Reference

- All server settings - [configuration](configuration.md)
- Use the REST API - [api](api.md)

## Help

- Fix common problems - [troubleshooting](troubleshooting.md)
- Report a bug or ask for a feature - [GitHub issues](https://github.com/rwobig93/Gameweaver/issues/new/choose)

## Glossary

| Term | Meaning |
| --- | --- |
| Gameweaver server | The web interface and API that you install once. It is written "the Gameweaver server" when it needs to be told apart from a game server |
| Host | A machine that runs Woven and your game servers. See [hosts](hosts.md) |
| Woven | The service (`gw-woven`) on each host that installs, runs, backs up and monitors the game servers of that host. It connects to the Gameweaver server |
| Game | An entry in your list of games that says how to install and run one kind of game server. See [games](games.md) |
| Game catalog | The public collection of ready-made game settings that Gameweaver reads. See [catalog](catalog.md) |
| Server | A game server: one installed and configured instance of a game on a host. See [game-servers](game-servers.md) |
| Profile | A named set of configuration values for a game. A server layers the game default, an optional shared profile and its own override. See [profiles](profiles.md) |
| Activity | A queued or running job on a host, such as an install, an update or a backup, with its progress. See [activity](activity.md) |
| Desired state | Whether a server should be running or stopped. The host keeps it that way |
| Grant | A permission given on one host, server or profile. See [permissions](permissions.md) |
| API token | A secret that lets a script act as an account. See [api](api.md) |
| Step-up | Asking for a second factor code again before a sensitive action |
| KEK | The key that encrypts stored secrets. See [secrets](secrets.md) |
| RCON | A game's remote control protocol |
| SteamCMD | Valve's command-line downloader for Steam games |

See every screen in the [screenshot gallery](../screenshots.md).

Back to the [documentation index](../README.md).
