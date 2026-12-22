# Manual games

Audience: administrators who add games that do not come from Steam.

A manual game has no Steam app id. Its server files come from files you upload or from a URL the server checks every hour. Both need the `game.manage` permission; listing the files needs `game.view`.

## Add a game and upload a file

1. Add the game with source `manual` (see [games](games.md)).
2. Upload a file. Send `multipart/form-data` to `POST /api/v1/games/<game id>/files` with these fields, in this order:

| Field | Required | Meaning |
| --- | --- | --- |
| `version` | yes | Letters, digits and `. _ + -`, at most 128 characters |
| `notes` | no | Free text, at most 2000 characters |
| `format` | no | `binary`, `zip` or `tar_gz`; chosen from the file name when absent |
| `make_current` | no | `true` to make this the file servers install |
| `file` | yes | The content; send it last |

```bash
curl -X POST "https://gameweaver.example.com/api/v1/games/<game id>/files" \
  -H "Authorization: Bearer <token>" \
  -F version=1.21.4 -F make_current=true -F file=@server.jar
```

The server streams the upload to disk and calculates its SHA-256 on the way, so a large file never sits in memory. The file name you send is only a label: it is never used as a path.

The default size limit is 2 GiB. Change it with the `files.max_upload_bytes` setting (1 MiB to 64 GiB). A larger upload is refused with `413` and nothing is kept.

## Manage versions

- `GET /api/v1/games/<game id>/files` lists the files, newest first, with size and SHA-256.
- `PATCH /api/v1/games/<game id>/files/<file id>` changes the version or notes. `{"current": true}` makes the file current; the previous current file stops being current in the same step.
- `DELETE /api/v1/games/<game id>/files/<file id>` removes a file. The current file of a game that servers use cannot be deleted: make another file current first.

Exactly one file of a game is current. Making a file current also records its version as the game's latest version.

### In the web interface

On the game page choose **Manage version files**. The dialog lists each file with its version, size and SHA-256 and lets you:

![Version files dialog](../images/screenshots/game-version-files.png)

- Upload a file with its version and notes. A progress bar shows the transfer; when it finishes, the SHA-256 that the server computed is shown so you can compare it with the publisher's value.
- **Set current** on another file; the **Current** badge moves to it.
- Edit the version or notes of a file, or delete it after confirming.

Below the versions table, **Version check** holds the URL, selectors, allowed hosts and automatic download options. **Test the check** runs the setup as it stands in the form, without saving it, and shows the version, download URL and hash each selector extracted or what went wrong.

## How hosts get the files

A host downloads a file from the server only while it runs an install or update for a server of that game. Any other request is refused with `403`. The download supports `Range` requests so an interrupted transfer resumes, and the `ETag` is the file's SHA-256. Files are never served inline to browsers.

## Check for new versions from a URL

A version check asks a URL for the newest version and, optionally, a download URL and a hash. Set it up with `PUT /api/v1/games/<game id>/version-check`:

```json
{
  "enabled": true,
  "auto_fetch": false,
  "allowed_download_hosts": ["piston-meta.mojang.com", "piston-data.mojang.com"],
  "config": {
    "url": "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json",
    "version_selector": "latest.release",
    "follow": { "url_selector": "$.versions[?@.id=='{version}'].url" },
    "download_url_selector": "downloads.server.url",
    "hash_selector": "downloads.server.sha1",
    "hash_algo": "sha1"
  }
}
```

- `url` is fetched with `GET`. It must be `https`.
- `allowed_download_hosts` lists every host the check may contact, including hosts it is redirected to. A host name or `*.suffix`. The URL itself must be on the list.
- `follow` makes one more request whose URL is taken from the first answer. `{version}` stands for the version found. The download selectors then read the second answer.
- `hash_algo` is `sha1` or `sha256` (default).

### Selectors

A selector picks one value out of the answer:

| Selector | Picks |
| --- | --- |
| `.` | The whole body as text, for a URL that returns only the version |
| `latest.release` | A JSON field (same as `$.latest.release`) |
| `versions[].id` | The first entry of an array (`[]` is `[*]`) |
| `$.versions[?@.id=='1.21.4'].url` | A JSONPath query (RFC 9535) |

The first match must be text or a number.

### Try it first

`POST /api/v1/games/<game id>/version-check/test` takes the same body, runs the check and returns what each selector found, plus one error per step that failed. Nothing is saved.

```json
{
  "version": "1.21.4",
  "follow_url": "https://piston-meta.mojang.com/v1/packages/.../1.21.4.json",
  "download_url": "https://piston-data.mojang.com/v1/objects/.../server.jar",
  "hash": "<sha1>",
  "errors": []
}
```

### What the hourly job does

The `manual.version_check` job runs the check of every game with `enabled` set. When the version is new, it records it, sets the game's latest version and notifies the account that saved the check.

With `auto_fetch` set (needs both download selectors), the job also downloads the file, compares it to the selected hash and stores it as the current file. A file that does not match is deleted and the failure is shown as `last_error` on the check. A SHA-1 hash only detects a damaged download; it does not protect against a malicious mirror, so prefer `sha256` where the vendor publishes one.

### Limits

The check uses the server's outbound guard: private, loopback and link-local addresses are refused unless an admin lists the host in `net.allowed_private_hosts`, answers are limited to 5 MiB, at most 3 redirects are followed and every hop must stay on `allowed_download_hosts`.

## Example: Minecraft Java Edition

Gameweaver ships a ready-made Minecraft Java definition. It is not added on its own; an administrator with `game.manage` adds it on demand. Adding it creates the manual game `minecraft-java`, its default profile and an enabled version check that downloads each new release.

### Before you install

1. Install Java on every host that will run it. Woven does not bundle or download Java; use the operating system's package manager. The newest Minecraft releases (26.1 and later) need Java 25, 1.20.5 to 1.21.x need Java 21 and 1.18 to 1.20.4 need Java 17. The server jar fails at start with an unsupported class file version when Java is older than the jar needs.

| System | Install |
| --- | --- |
| Debian, Ubuntu | `sudo apt install openjdk-25-jre-headless` (use `openjdk-21-jre-headless` for Minecraft 1.20.5 to 1.21.x) |
| Fedora, RHEL | `sudo dnf install java-25-openjdk-headless` |
| Windows | `winget search Temurin`, then install the package for the required major version, or use the vendor installer |

On Ubuntu the package comes from the universe repository. If a package is not available on your system, install a JDK or JRE of the required major version from your vendor. Run `java -version` to confirm it.

2. Read the Minecraft EULA at <https://www.minecraft.net/en-us/eula>. Gameweaver never accepts it for you: `eula.txt` is written with `eula=false` until a person accepts it for the server, and Minecraft exits at start while it says `false`.

### Check the version lookup

The definition looks up versions with the Mojang version manifest:

- `https://piston-meta.mojang.com/mc/game/version_manifest_v2.json` names the latest release (`latest.release`) and the URL of each version's document.
- That document gives `downloads.server.url` and `downloads.server.sha1`. The jar is only stored when it matches the SHA-1. A SHA-1 detects a damaged download; it does not prove the file came from Mojang, so keep `allowed_download_hosts` limited to `launchermeta.mojang.com`, `piston-meta.mojang.com` and `piston-data.mojang.com`.

Use `POST /api/v1/games/<game id>/version-check/test` to see what each selector finds before relying on the hourly job.

### Server settings

| Setting | Source |
| --- | --- |
| Game port | `server-port` in `server.properties` |
| Player limit, message of the day | `max-players`, `motd` |
| RCON | `enable-rcon`, `rcon.port`, `rcon.password` (the password is a secret) |
| Memory | `-Xms` and `-Xmx` of the java command line |

The server starts with `java -Xms<min> -Xmx<max> -jar server.jar --nogui`. It is ready when the console prints `Done (` or the status query answers on the game port. Stopping sends `stop` on the console and waits up to 60 seconds, which is enough for the world to be saved before the process ends.

The JVM needs to generate code at run time, so a service hardened with `MemoryDenyWriteExecute` cannot run it. Always keep `-Xmx` below the memory you want the server to use.

### When Mojang requires a newer Java

The Java major version the definition expects is `requires.java_min_major` in the definition of the built-in game (now 25, the level of the newest releases). Mojang names the major each version needs in `javaVersion.majorVersion` of that version's document. When Mojang raises it, install the new Java on the hosts first; the built-in value changes with a Gameweaver release.

## Install, update and roll back on a host

When you create, install or update a server of a manual game, Gameweaver sends the host the game's current file (its id, SHA-256 and size), where it goes and the licence acceptance recorded for the server. It refuses with `409` before anything is queued when:

| Code | Cause |
| --- | --- |
| `no_game_file` | The game has no current file. Upload one and make it current |
| `acceptance_required` | The game has a licence and nobody accepted it for this server. Set `eula_accepted` on the server |
| `install_target_unknown` | The current file is a single file, but the game's definition does not name exactly one program to place it as |
| `definition_invalid` | The server's resolved definition has errors |

Woven installs a manual game the same way for a first install and an update.

1. Before anything is downloaded, Woven checks the game's requirements. A game with a licence (the Minecraft EULA) is refused with `acceptance_required` unless the install carries a recorded acceptance (who and when). A game that needs Java is refused with `java_missing` or `java_too_old` when `[runtime.interpreters] java` in `woven.toml` is not set or reports a lower major version than the game's `requires.java_min_major`.
2. A running server is stopped through Woven first; an install that does not ask for that is refused with `server_running`.
3. The file is downloaded into a directory only Woven can write, from the server's file store or from a vendor URL. A dropped connection resumes where it stopped, with three attempts. A vendor URL must use `https`, its host (and the host of every redirect) must be in the game's `allowed_download_hosts`, and addresses in private, link-local and metadata ranges are always refused.
4. The hash is verified before any file is placed. A wrong hash deletes the download and fails with `hash_mismatch`; the server directory is not touched.
5. A single file is copied into place; an archive (zip, tar, tar.gz) is extracted with limits on entries, size and compression ratio. Entries that leave the server directory, links, devices and anything inside `.gameweaver` fail the install.
6. Files the new version replaces are kept in `.gameweaver/previous` with a manifest. Files the new version does not contain (worlds, saves, settings) are never touched. The previous files stay until the next update replaces them.

To roll back, stop the server and send `POST /api/v1/servers/<id>/rollback` (needs `server.edit`). Woven puts the kept files back, removes the files the update added and restores the previous version number. The answer is `409` with `rollback_unsupported` for a Steam game and `server_not_installed` for a server without files; the activity fails with `server_running` while the server runs and with `no_previous` when nothing was kept.

### First-run discovery

A game can write its default configuration only by running once. When discovery is enabled for the install, Woven starts the server, waits until it is ready or the delay has passed (20 seconds by default), stops it gracefully and reports the files that appeared. The server's configuration is applied afterwards on top of those files. Gameweaver does not request discovery for installs yet.
