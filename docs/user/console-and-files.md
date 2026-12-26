# Console and files

Audience: people who run game servers

This page shows how to read a server's console, send commands and manage its files

## Read the console

1. Open the server
2. Open the **Console** tab

The tab needs `server.console.read`. The view follows the newest line:

- Scroll up to pause, then choose **Jump to latest** to follow again
- Use **Search output** to highlight matches, and **Matches only** to hide the rest
- Choose **Download visible** to save what is shown as a text file
- Use **Output of** when the game runs several processes

The browser keeps the last 10,000 lines. Older output is under the **Logs** tab

![Console tab with live output and a command box](../images/screenshots/overview-console.png)

## Send a command

1. Type it in the command field
2. Press Enter or choose **Send**

Up and Down step through earlier commands. You need `server.console.write`, and the server must be running

## Use RCON

RCON is a game's remote control protocol, with a reply to each command

1. Turn on the **RCON** switch next to the command field
2. Send the command. The reply shows in the console

The switch appears only when the game supports RCON

Every command is recorded in the [audit log](audit.md). Values that look like passwords are hidden, but do not type secrets into the console

## Manage files

Open the server's **Files** tab (needs `server.files.read`). To change anything you need `server.files.write`

| To | Do this |
| --- | --- |
| Edit a text file | Select it, edit, choose **Save file** |
| Upload a file | Choose **Upload**. Turn on **Replace files that already exist when uploading** to overwrite |
| Create a folder | Choose **New folder** |
| Download, rename or delete | Use the buttons on the file's row |
| Fix file permissions | Choose **Repair permissions**, for example after copying files onto the host by hand |

![Files tab with a settings file open in the editor](../images/screenshots/user-files.png)

- The editor opens UTF-8 text files up to 5 MiB. Download other files instead
- If the file changed while you edited it, the save is refused. Choose **Reload and discard my edit**
- Changes are refused while the server is installing, updating, rolling back or restoring
- Links are shown but never followed, and nothing outside the server folder is reachable

## API

| What | Route |
| --- | --- |
| Recent console output | `GET /api/v1/servers/<id>/console?since_seq=<n>` |
| Live output | WebSocket topic `console:<id>`; see the [API](api.md) |
| Console input | `POST /api/v1/servers/<id>/console` with `{"line": "..."}` |
| RCON command | `POST /api/v1/servers/<id>/rcon` with `{"command": "..."}` |
| List a folder, read a file | `GET .../files?path=<dir>`, `GET .../files/content?path=<file>` |
| Save a file | `PUT .../files/content?path=<file>&expected_modified_at=<ms>` with `{"content": "..."}` |
| Upload or download | `POST .../files/transfers` with `{"path": "...", "direction": "upload"}` for a token, then `POST .../files/upload` or `GET .../files/download` with `path` and `token` |
| Delete, rename, new folder, repair | `DELETE .../files?path=<path>`, `POST .../files/rename`, `.../files/mkdir`, `.../files/repair-permissions` |

A transfer token works once, for 60 seconds. Uploads are limited by **Largest upload (bytes)** (`files.max_upload_bytes`)

For a game with several processes, add `?step=<key>` to the read, `"step"` to the input and `:<key>` to the topic. Input is one line of at most 1 KiB

Back to the [user guide](README.md)
