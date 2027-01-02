# Gameweaver

<p align="center"><img src="assets/brand/gameweaver-transparent.svg" alt="Gameweaver logo" width="160" height="160"></p>

Run game servers on your own Windows and Linux machines, and manage them all from one web page.

Gameweaver is a ground-up rebuild of the [original C# and Blazor version](https://github.com/rwobig93/GameWeaver-OG) in Rust with a React frontend.

The game pictures in these screenshots are placeholders drawn for the demo, out of respect for the owners of the real artwork. In Gameweaver, pictures come from Steam or are uploaded by the users of your server.

| All your servers on one page | One game server |
| --- | --- |
| [![Dashboard with server counts, open problems and four favorite servers](docs/images/screenshots/overview-dashboard.png)](docs/screenshots.md) | [![Page of a running game server with its details and ports](docs/images/screenshots/overview-server.png)](docs/screenshots.md) |
| **Live console** | **Backups** |
| [![Console of a game server with live output and a command box](docs/images/screenshots/overview-console.png)](docs/screenshots.md) | [![Backups tab with five backups and a schedule](docs/images/screenshots/user-backups.png)](docs/screenshots.md) |

See more in the [screenshot gallery](docs/screenshots.md).

## What you can do

- Create, start, stop and update game servers, with a live console, usage graphs and a settings editor
- Run Steam games, and games from outside Steam such as Minecraft, with mods
- Manage several machines from one place
- Back up and restore your game servers and Gameweaver itself
- Share servers with other people, control what each of them can do, and see who changed what
- Update Gameweaver from the web page, and roll back if something goes wrong
- Get notified by email, webhook or Discord

## Quick start

You need a machine for the Gameweaver server and a Windows or Linux machine for your games. Each game machine (a host) runs Woven, the Gameweaver service that runs your game servers.

1. Install the server with [Docker](docs/user/install-server-docker.md), on [Linux](docs/user/install-server-linux.md) or on [Windows](docs/user/install-server-windows.md)
2. Open it in your browser and [create the first admin](docs/user/getting-started.md)
3. [Install Woven](docs/user/install-woven.md) on each host: copy the one command from **Hosts > Add host**, run it on the host and paste the token when asked
4. [Create your first game server](docs/user/first-game-server.md)

Put a [reverse proxy](docs/user/reverse-proxy.md) with HTTPS in front of the server before anyone else uses it.

## Game catalog

The [game catalog](docs/user/catalog.md) is a public collection of ready-made game server settings, on [GitHub](https://github.com/rwobig93/Gameweaver-Catalog) and [GitLab](https://gitlab.wobig.tech/applications/gameweaver-catalog). Your server gets it once a day. Its entries have not been tested on real servers: [what Untested means and how to test one](docs/user/catalog.md#what-untested-means)

## Supported platforms

| Platform | Support |
| --- | --- |
| Ubuntu 24.04 (x86_64) | Tested |
| Windows 11 (x86_64) | Tested |
| Server container (amd64) | Tested |
| Other systems, and arm64 | Built and may work, but best effort |

## Downloads

- [GitHub releases](https://github.com/rwobig93/Gameweaver/releases): packages for Linux and Windows
- Server container image: `ghcr.io/rwobig93/gameweaver:<version>`, where `<version>` is a release number such as `1.2.3`

Releases are signed. The install guides show how to check your download.

## Documentation

- [User guide](docs/user/README.md): install, use and look after Gameweaver
- [Developer docs](docs/dev/README.md): architecture, setup and releases

## Feedback and security

[Open an issue](https://github.com/rwobig93/Gameweaver/issues/new/choose) to report a bug, ask for a feature or ask for a game. You need a GitHub account.

Do not open a public issue for a security problem. Follow the [security policy](SECURITY.md) instead.

## Development

The code and pipelines are on [GitLab](https://gitlab.wobig.tech/applications/gameweaver). Pipelines are visible to project members only. The [GitHub repository](https://github.com/rwobig93/Gameweaver) is a mirror, and pull requests there are not merged. See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

Gameweaver is released under the [MIT License](LICENSE).
