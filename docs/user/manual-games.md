# Manual games

Audience: people who add games that do not come from Steam

A manual game gets its server files from uploads or from a URL the server checks every hour. Changing one needs `game.manage`

## Add a game and upload a file

1. [Add the game](games.md#add-a-game) with source **Manual**
2. Open the game and choose **Manage version files**
3. Enter the **Version** and any **Notes**
4. Pick the **File**: a zip, tar.gz or tar.xz archive, or a single program or jar
5. If the publisher has one file per system, pick the **Hosts** it is for
6. Turn on **Make this the current file**, then choose **Upload**

When the upload ends, the SHA-256 is shown. Compare it with the publisher's value

![Version files dialog with three versions and the upload form](../images/screenshots/admin-version-files.png)

Uploads are limited to **Largest upload (bytes)**, 2 GiB by default

## Manage versions

In **Manage version files**:

- **Set current** picks the file that servers install
- The row buttons edit the version and notes, or delete the file

The current file of a game with servers cannot be deleted. Make another one current first

A file for Windows or Linux hosts is current for that system only. Such a host installs it instead of the current file for all hosts. A server shows **Update available** only when the file for its host has another version. Making a file for all hosts current replaces the others

## Check a URL for new versions

1. Open the game and find **Version check**
2. Enter **URL to fetch** and **Version selector**
3. Optional: open **Advanced** and name the download with **Download URL selector** or **Download URL**, and its hash with **Hash selector** or **Hash file URL**
4. Enter **Allowed download hosts**, one per line. Every host the check uses must be on it, also those a download is redirected to
5. Choose **Test the check** to see what each selector finds. Nothing is saved
6. Turn on **Check hourly**, and **Download new versions automatically** if you want
7. Choose **Save version check**

**Advanced** holds all optional fields. It is open when one of them has a value, and opens when saving refuses one of them

A game is checked only while it has a server, on any host, running or stopped. Before that the page shows **Checked once the game has a server**, and **Test the check** still works. After its last server is deleted, checks and downloads stop and the files stay

You are notified of a new version. An automatic download is checked against the hash and made current. A file that does not match is deleted and the check shows the error. When you uploaded the new version yourself, nothing is downloaded. Your file is made current if the system has no current file yet; an older file you chose stays current

### The first server

If new versions are downloaded automatically, you can create a server before the game has a file. Creating it starts the check, and the install waits for the file. **Activity** shows **Waiting for game file**, then **Downloading game file**

- All servers of the game wait for the same download
- A file you upload meanwhile is used at once
- You can cancel the install, or delete the server
- If the last check is more than a day old, the install waits up to 2 minutes for a newer file, then uses the one that is there
- If the check or the download fails and there is no older file, the install fails. Fix the cause, then install again

Without automatic downloads, upload a file before you create the first server

### What the hash proves

Without a published hash nothing is downloaded: you are notified, get the file yourself and upload it

A matching hash shows that the file arrived as the publisher's site describes it. It does not show that the file is safe: whoever controls that site can change the file and the hash together. SHA-1 only detects a damaged download, so prefer SHA-256

### Selectors

| Selector | Picks |
| --- | --- |
| `.` | The whole answer, for a URL that returns only the version |
| `latest.release` | A JSON field |
| `versions[].id` | The first entry of a list |
| `$.versions[?@.id=='1.21.4'].url` | A JSONPath query |

In every selector after the first, `{version}` stands for the version found. A hash may start with `sha256:` or `sha1:`, as on GitHub

**Second request selector** reads a URL from the first answer and fetches it too. **Second request URL** builds that URL instead. The download selectors then read the second answer

### Build addresses from the version

Use these fields when the answer names only a version:

| Field | Example |
| --- | --- |
| **Download URL** | `https://example.com/server-{version}.zip` |
| **Hash file URL** | `https://example.com/server-{version}.zip.sha256` |
| **File name** | `server-{version}.zip`, when the download URL does not end with it |
| **More values** | `build = $.builds[0].id`, to use `{build}` in the fields of this table |
| **Version to record** | `{version}-{build}`, when one version has several builds |
| **Version inside a file name** | `server-{version}.zip`, when the version selector gives a file name or URL |
| **Name for Windows**, **Name for Linux** | `win-x64` and `linux-x64`, when each system has its own file. `{os}` then stands for the name in the download URL, the file name and the hash, in selectors too |

- The host is fixed, on **Allowed download hosts**, and always `https`
- A value may contain letters, digits and `. _ + -` only
- The hash file holds only the hash, or a list with a hash and a file name per line. The line of the download's file name counts

The check refuses private addresses unless the host is in **Allowed private hosts**

## Example: Minecraft Java Edition

Gameweaver ships a Minecraft Java definition. Open **Games**, choose **Add from catalog** and choose **Add** on Minecraft Java (needs `game.manage`)

You get the game, its default profile and a version check that downloads each new release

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

Read the [Minecraft EULA](https://www.minecraft.net/en-us/eula). You accept it per server. Until then Gameweaver does not install or start the server, see [accept the license](game-servers.md#accept-the-license-of-a-game)

## Install, update and roll back on a host

Servers of a manual game install the current file. [Update and roll back](game-servers.md#update-or-roll-back-the-game) work from the server page

An update works file by file:

- Files of the new version replace the old ones. Files that the last version brought and the new one lacks go away, unless they changed
- Everything else stays, such as worlds, saves, logs and mods, in every folder
- In the save and backup folders of the game definition, a file that changed since the last install stays, even if the new version has one with the same name. To get the file of the new version, delete yours before the update
- A file that changed anywhere else, such as a settings file that comes with the game, is replaced if the new version has it. Your copy moves to a numbered folder in `.gameweaver/kept` in the server's folder

The activity of the update names the first of the files that stayed and of those that moved, with their new place. No update or roll back deletes anything in `.gameweaver/kept`. Delete the folders in it when you no longer need them, because every update can add one

One previous version is kept. A roll back puts its files back, also those the update moved to `.gameweaver/kept`. What was created since the update stays. If the game or you changed a file since the update and the old one comes back to its place, a save stays as it is, and any other file moves to `.gameweaver/kept` first. After the first install there is no previous version, so a roll back is refused

### After an update from an older Woven

Woven 0.2.0 and older replaced folders as a whole. If a game saves inside its program folder, one update moved the saves away. The next update with a newer Woven puts everything that was moved into `.gameweaver/kept/1` in the server's folder and never deletes it. Look there for missing saves, copy them back while the server is stopped, then delete the folder

The first update after that cannot tell which files the last version brought or whether you changed them:

- Files the new version no longer has stay, and so do existing files in save and backup folders
- Any other file the new version has is replaced. The old one is only in `.gameweaver/previous/files` until the next update. If you changed files that come with the game, copy them before you update again

### When an install fails

| Code | Fix |
| --- | --- |
| `no_game_file` | Upload a file and make it current |
| `game_file_failed` | The version check or its download failed. The error is under **Version check** on the game page. Fix it, or upload a file, then install again |
| `game_file_timeout` | The download took longer than 2 hours. Install again, or upload the file |
| `version_check_off` | The version check was turned off or no longer downloads while the install waited. Turn it on, or upload a file |
| `install_waiting` | An install already waits for the file. Wait for it or cancel it in **Activity** |
| `acceptance_required` | Accept the game's license for the server |
| `install_target_unknown` | The game definition must name exactly one program for a single-file version |
| `definition_invalid` | Fix the errors in the server's profiles |
| `java_missing`, `java_too_old` | Install the Java version the game needs and set it in `woven.toml` |
| `woven_too_old` | The host needs a newer Woven for this game, its profile or a tar.xz archive. [Update Woven](updates.md#woven-updates-for-hosts), or upload the file as zip or tar.gz |
| `archive_folder_missing` | The archive has another structure than the game definition expects. Correct `archive_folder` in the game's default profile |
| `saves_in_old_folder` | The new version keeps its files in another folder, and your saves would stay behind. The message names both folders. Stop the server, move the saves with the [file manager](console-and-files.md), then update again. Nothing was changed |
| `dotnet_missing` | Install the .NET runtime the game needs, or set `dotnet` in `woven.toml` |
| `hash_mismatch` | The download was damaged or altered. Nothing was changed; try again |
| `install_path_conflict` | A file or folder of yours has the name that the other version needs for a folder or file. The message names it. Move or rename it. Nothing was changed |
| `install_linked_folder` | A folder the version writes to is a link. Put a real folder in its place. Links to save folders are fine and stay as they are |
| `install_too_many_files` | The version has more files than Woven can keep a list of |
| `server_running` | Stop the server first |
| `rollback_layout_changed` | The last update moved the server files to other folders. Restore a [backup](backups.md) instead |
| `rollback_unsupported`, `server_not_installed` | There is nothing to roll back |
| `no_previous` | There is no version before this one. If there was one and the host has Woven 0.2.0 or older, [update Woven](updates.md#woven-updates-for-hosts) first |

## API

| Call | Purpose |
| --- | --- |
| `GET /api/v1/games/<id>/files` | List versions |
| `POST /api/v1/games/<id>/files` | Upload as `multipart/form-data`: `version`, optional `notes`, `format` (`binary`, `zip`, `tar_gz`, `tar_xz`), `os` (`windows`, `linux`), `make_current`, then `file` last |
| `PATCH`, `DELETE /api/v1/games/<id>/files/<file id>` | Edit, make current (`{"current": true}`) or delete |
| `PUT /api/v1/games/<id>/version-check` | Save a version check |
| `POST /api/v1/games/<id>/version-check/test` | Test one without saving |

```bash
curl -X POST "https://gameweaver.example.com/api/v1/games/<game id>/files" \
  -H "Authorization: Bearer <token>" \
  -F version=1.21.4 -F make_current=true -F file=@server.jar
```

A version check body holds `enabled`, `auto_fetch`, `allowed_download_hosts` and `config`:

| Field of `config` | In the form |
| --- | --- |
| `url`, `version_selector` | **URL to fetch**, **Version selector** |
| `follow.url_selector` or `follow.url_template` | **Second request selector** or **Second request URL** |
| `download_url_selector` or `download_url_template` | **Download URL selector** or **Download URL** |
| `hash_selector` or `hash_file.url_template`, and `hash_algo` | **Hash selector** or **Hash file URL**, and the algorithm |
| `file_name_template`, `version_template`, `values` | **File name**, **Version to record**, **More values** |

Back to the [user guide](README.md)
