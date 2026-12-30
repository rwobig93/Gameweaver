# Steam games and Steam accounts

Audience: people who run Steam game servers

Hosts download Steam games with SteamCMD, Valve's command-line downloader. Most dedicated servers download without signing in. Some need a Steam account that owns the game

## Install a Steam game

[Create the server](game-servers.md#create-a-server) as usual. The host downloads SteamCMD the first time it needs it

The disk needs free space for the game plus 10%, or 20 GB when the size is unknown. Change the fallback with `[steamcmd] min_free_gb` in `woven.toml`

On Linux, SteamCMD needs [32-bit libraries](#when-an-install-fails)

Some games have their dedicated server on another branch of Steam than the usual one, such as `evrima` of The Isle. The profile of the game names it, and hosts install from it. When a profile changes the branch, installed servers move to it with their next update; make a backup first, because the game may not read its worlds after going back

## Use a Steam account

Use a separate Steam account for game servers, not your own. Steam accounts are set up through the API, not the web page

1. Store the account: `POST /api/v1/steam-accounts` with `label`, `username`, `password` and `guard_mode` (`none`, `email` or `mobile`)
2. Choose it for your server: `PUT /api/v1/servers/<id>/steam-account` with `{"steam_account_id": "<id>"}`
3. Install or update the server

- Storing or changing an account needs a browser sign-in, not an [API token](api.md). With a second factor, you need a code entered in the last 10 minutes
- The password is stored encrypted and never shown again. It cannot contain `"`
- A server can use only an account of its owner. After an ownership transfer, choose a new one

## Enter a Steam Guard code

Steam Guard is Steam's second factor. When Steam asks for a code:

1. Open the server's **Activity** tab
2. Type the code from the email or the Steam app in **Steam Guard code**
3. Choose **Send code**

Only the person who started the install or the account's owner can send it, within 5 minutes. With the mobile app you can also approve the sign-in there. Later updates usually need no code

## When an install fails

| Code | What to do |
| --- | --- |
| `disk_full` | Free space on the host's disk, or lower `min_free_gb` if the game is small |
| `steam_login_failed` | Check the account name and password |
| `steam_rate_limited` | Wait an hour, then try again |
| `steam_no_subscription` | The account does not own the game |
| `steam_guard_invalid`, `steam_guard_timeout` | Start the install again and send the code within 5 minutes |
| `steam_update_interrupted`, `steam_update_failed` | Try again later, or update with file verification |
| `steamcmd_missing_libraries` | Debian, Ubuntu: `sudo dpkg --add-architecture i386 && sudo apt-get update && sudo apt-get install lib32gcc-s1`. Fedora, RHEL 9: `sudo dnf install glibc.i686 libstdc++.i686`. RHEL 10 and its rebuilds cannot run SteamCMD |
| `steamcmd_unavailable` | The host is not set up to run SteamCMD; see [install Woven](install-woven.md) |
| `steam_link_planted` | A link appeared in the server folder during the download. Check the server's mods before you install again |

A warning that SteamCMD changed means Valve's download differs from the last one. Check that it is a genuine release

## API

| What | Route | Who |
| --- | --- | --- |
| List accounts | `GET /api/v1/steam-accounts` | Your own; admins see all |
| Store an account | `POST /api/v1/steam-accounts` | Anyone signed in |
| Read or delete | `GET` or `DELETE /api/v1/steam-accounts/<id>` | Owner or admin |
| Change | `PATCH /api/v1/steam-accounts/<id>` | Owner |
| Choose for a server | `PUT /api/v1/servers/<id>/steam-account`, `null` for no account | `server.edit` |
| See a server's account | `GET /api/v1/servers/<id>/steam-account` | `server.view` |

Back to the [user guide](README.md)
