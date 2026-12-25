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
- Choose a theme and motion setting - [themes](themes.md)

## Use

- See your hosts, their hardware, metrics and Woven versions - [hosts](hosts.md)
- Add and find games in the catalogue - [games](games.md)
- Run manual (non-Steam) games - [manual-games](manual-games.md)
- Layer game defaults, shared profiles and server overrides - [profiles](profiles.md)
- Create, start, stop, delete and keep game servers running - [game-servers](game-servers.md)
- Follow and cancel activities on your hosts - [activity](activity.md)
- Back up and restore game servers - [backups](backups.md)
- Install, update and remove mods - [mods](mods.md)
- Read notifications, get them by email and send alerts to a webhook or Discord - [notifications](notifications.md)
- Charge server tokens for creating servers - [currency](currency.md)

## Administer

- Update and roll back Gameweaver and Woven - [updates](updates.md)
- Back up and recover the Gameweaver server - [backup-and-recovery](backup-and-recovery.md)
- Manage users and roles, change settings, limit which addresses get in, show banners, and run background jobs - [admin](admin.md)
- Set up email (SMTP) - [email](email.md)
- Sign in with an identity provider (SSO) - [sso](sso.md)
- Manage and recover accounts - [accounts](accounts.md)
- Roles, sharing and permission limits - [permissions](permissions.md)
- Secure your installation - [security](security.md)
- Read the audit log - [audit](audit.md)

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
| Game | An entry in the catalogue that says how to install and run one kind of game server. See [games](games.md) |
| Server | A game server: one installed and configured instance of a game on a host. See [game-servers](game-servers.md) |
| Profile | A named set of configuration values for a game. A server layers the game default, an optional shared profile and its own override. See [profiles](profiles.md) |
| Activity | A queued or running job on a host, such as an install, an update or a backup, with its progress. See [activity](activity.md) |

See every screen in the [screenshot gallery](../screenshots.md).

Back to the [documentation index](../README.md).
