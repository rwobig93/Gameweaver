# Manual games

Audience: people who add games that do not come from Steam

A manual game gets its server files from uploads or from a URL the server checks every hour. Changing one needs `game.manage`

## Add a game and upload a file

1. [Add the game](games.md#add-a-game) with source **Manual**
2. Open the game and choose **Manage version files**
3. Enter the **Version** and any **Notes**
4. Pick the **File**: a zip or tar.gz archive, or a single program or jar
5. Turn on **Make this the current file**, then choose **Upload**

When the upload ends, the SHA-256 is shown. Compare it with the publisher's value

![Version files dialog with three versions and the upload form](../images/screenshots/admin-version-files.png)

Uploads are limited to **Largest upload (bytes)**, 2 GiB by default

## Manage versions

In **Manage version files**:

- **Set current** picks the file that servers install
- The row buttons edit the version and notes, or delete the file

The current file of a game with servers cannot be deleted. Make another one current first

## Check a URL for new versions

1. Open the game and find **Version check**
2. Enter **URL to fetch** and **Version selector**
3. Optional: add the **Download URL selector** and **Hash selector**
4. Enter **Allowed download hosts**, one per line. The URL's own host must be on it
5. Choose **Test the check** to see what each selector finds. Nothing is saved
6. Turn on **Check hourly**, and **Download new versions automatically** if you want
7. Choose **Save version check**

You are notified of a new version. An automatic download is checked against the hash and made current. A file that does not match is deleted and the check shows the error. Prefer SHA-256: SHA-1 only detects a damaged download

### Selectors

| Selector | Picks |
| --- | --- |
| `.` | The whole answer, for a URL that returns only the version |
| `latest.release` | A JSON field |
| `versions[].id` | The first entry of a list |
| `$.versions[?@.id=='1.21.4'].url` | A JSONPath query |

**Second request selector** reads a URL from the first answer and fetches it too; `{version}` stands for the version found. The download selectors then read the second answer

The check refuses private addresses unless the host is in **Allowed private hosts**

## Example: Minecraft Java Edition

Gameweaver ships a Minecraft Java definition. There is no button for it yet. With an [API token](api.md) that has `game.manage`:

```bash
curl -X POST "https://gameweaver.example.com/api/v1/catalog/builtins/minecraft-java" \
  -H "Authorization: Bearer <token>"
```

You get the game, its default profile and a version check that downloads each new release. `409` means it is already there

### Install Java

Install Java on every host that runs the game. Woven does not install it

| Minecraft | Java |
| --- | --- |
| 26.1 and later | 25 |
| 1.20.5 to 1.21.x | 21 |
| 1.18 to 1.20.4 | 17 |

| System | Install (Java 25) |
| --- | --- |
| Debian, Ubuntu | `sudo apt install openjdk-25-jre-headless` |
| Fedora, RHEL | `sudo dnf install java-25-openjdk-headless` |
| Windows | Install a Java 25 build from your vendor, for example Temurin |

Check with `java -version`. Woven must also know where Java is: `[runtime.interpreters] java` in `woven.toml`

### License

Read the [Minecraft EULA](https://www.minecraft.net/en-us/eula). You accept it per server. Until then `eula.txt` says `eula=false` and Minecraft exits at start

## Install, update and roll back on a host

Servers of a manual game install the current file. [Update and roll back](game-servers.md#update-or-roll-back-the-game) work from the server page

An update replaces only the files the new version contains. Worlds, saves and settings are not touched. One previous version is kept for rollback

### When an install fails

| Code | Fix |
| --- | --- |
| `no_game_file` | Upload a file and make it current |
| `acceptance_required` | Accept the game's license for the server |
| `install_target_unknown` | The game definition must name exactly one program for a single-file version |
| `definition_invalid` | Fix the errors in the server's profiles |
| `java_missing`, `java_too_old` | Install the Java version the game needs and set it in `woven.toml` |
| `hash_mismatch` | The download was damaged or altered. Nothing was changed; try again |
| `server_running` | Stop the server first |
| `rollback_unsupported`, `server_not_installed`, `no_previous` | There is nothing to roll back |

## API

| Call | Purpose |
| --- | --- |
| `GET /api/v1/games/<id>/files` | List versions |
| `POST /api/v1/games/<id>/files` | Upload as `multipart/form-data`: `version`, optional `notes`, `format` (`binary`, `zip`, `tar_gz`), `make_current`, then `file` last |
| `PATCH`, `DELETE /api/v1/games/<id>/files/<file id>` | Edit, make current (`{"current": true}`) or delete |
| `PUT /api/v1/games/<id>/version-check` | Save a version check |
| `POST /api/v1/games/<id>/version-check/test` | Test one without saving |

```bash
curl -X POST "https://gameweaver.example.com/api/v1/games/<game id>/files" \
  -H "Authorization: Bearer <token>" \
  -F version=1.21.4 -F make_current=true -F file=@server.jar
```

A version check body holds `enabled`, `auto_fetch`, `allowed_download_hosts` and `config` (`url`, `version_selector`, `follow.url_selector`, `download_url_selector`, `hash_selector`, `hash_algo`)

Back to the [user guide](README.md)
