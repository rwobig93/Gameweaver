# Gameweaver

<p align="center"><img src="assets/brand/gameweaver-transparent.svg" alt="Gameweaver" width="160" height="160"></p>

Gameweaver is a self-hosted manager for game servers. A web interface and API control game servers on one or more Windows and Linux hosts. Steam games install through SteamCMD; manual (non-Steam) games such as Minecraft run from a game definition. Each host runs Woven (`gw-woven`), a service that installs, runs, backs up and monitors the game servers on that host.

[![Dashboard](docs/images/screenshots/dashboard.png)](docs/screenshots.md)

| Server detail | Create server wizard |
| --- | --- |
| [![Server overview](docs/images/screenshots/server-overview.png)](docs/screenshots.md) | [![Create server wizard](docs/images/screenshots/wizard-game.png)](docs/screenshots.md) |

See every screen in the [screenshot gallery](docs/screenshots.md).

## Features

- Create, start, stop, update and delete game servers from a five-step wizard, with a live console, metrics and a configuration editor
- Steam and manual games, a game catalogue you can extend and share, and mod management
- Several hosts from one place; each game server runs in its own isolated unit under a separate account
- Backups and restores of game servers and of the Gameweaver database
- Roles and per-server sharing, an optional second factor, sign-in with an identity provider and an audit log
- Notifications by email, webhook and Discord
- Updates from the web interface with rollback, and Woven updates pushed from the server without internet access on the hosts
- A REST API for everything the interface does
- Signed releases that you can check with the standalone `gameweaver-verify`

## Quick start

1. Install the server with one of
   - [Docker](docs/user/install-server-docker.md) (container image)
   - [Linux](docs/user/install-server-linux.md) (tarball, `.deb` or `.rpm`)
   - [Windows](docs/user/install-server-windows.md) (zip or setup program)
2. [Create the first admin and set up email](docs/user/getting-started.md)
3. [Install Woven on each game host](docs/user/install-woven.md) and enroll it with the token from **Hosts > Add host**
4. [Create your first game server](docs/user/first-game-server.md)

Put a [reverse proxy](docs/user/reverse-proxy.md) with TLS in front of the server before anyone else uses it.

Ubuntu 24.04, Windows 11 (x86_64) and the amd64 server container are tested. Other systems and architectures are built and may work, but are best effort.

## Documentation

- [User guide](docs/user/README.md): install, configure, operate
- [Developer docs](docs/dev/README.md): architecture, conventions, setup, release process
- [Contributing](CONTRIBUTING.md)
- [Security policy](SECURITY.md)
- [License](LICENSE) (MIT)
