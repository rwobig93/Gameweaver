# Manage accounts

Audience: people who install and run Gameweaver.

This page covers creating the first admin account, the account emails (address confirmation, self-registration, forgotten passwords, invitations and address changes) and recovering access from the server host when nobody can sign in. Creating the first admin and the recovery commands never need email, so they work before SMTP is set up. Everything else on this page needs [email](email.md) to be set up and verified first.

## Create the first admin

A new installation has no accounts and no default password. On its first start the server creates a one-time setup token and prints it to standard output, not to the log file:

```text
First-run setup: open the web UI and enter this setup token to create the admin account:

    <token>
```

The token is also stored in `setup-token` in the data directory, readable only by the service user, until setup completes. Where to find it:

| Install | Where the token is |
| --- | --- |
| Linux service | the journal of the first start (`journalctl -u <unit>`), or `/var/lib/gameweaver/setup-token` |
| Docker | `docker logs <container>` output of the first start, or `/data/setup-token` inside the container |
| Windows service | `%ProgramData%\Gameweaver\data\setup-token` |

Open the web UI, enter the token, and choose the admin's username, email address and password. The account holds the built-in Admin role (see [permissions](permissions.md)) and works at once; email is configured afterwards. The token stops working when setup completes, and the file is deleted.

Later starts do not print a new token. While setup is still pending they print where the existing token is.

## Confirm an email address

An address counts as confirmed once its owner opens the link sent to it. The first admin's address starts unconfirmed and the admin can still sign in; accounts created from an invitation start confirmed, and an account that registered itself cannot sign in until it confirms. Without a confirmed address an account gets no password reset emails.

Someone who has not confirmed yet asks for a new link with `POST /api/v1/auth/verify-email/resend` and the address. The link opens `<public URL>/verify-email#token=...` and works for 24 hours; the page sends the token to `POST /api/v1/auth/verify-email`.

## Let people register

An Admin turns on `auth.registration_enabled` so people can create their own account with `POST /api/v1/auth/register`, sending a `username`, an `email` and a `password`. Turning it on needs verified SMTP (`409 smtp_not_ready` until then), is limited to Admins, is audited and notifies every Admin. While it is off the route answers `404`, and so it does while SSO-only mode is on. The sign-in page shows a "Create an account" link only while registration is open, taken from `registration_enabled` in `GET /api/v1/auth/providers`.

- The answer is always the same `202`, whether or not the username or address is already taken, so nobody can use the form to find out who has an account. The account is created afterwards, only when both are free, and a confirmation email goes to the address. Nothing is sent to an address that already has an account, and a name or address held by an account that is still waiting for its confirmation counts as taken
- The new account has no roles. It cannot sign in until its address is confirmed: signing in before then fails exactly like a wrong password and counts against the sign-in limits. The link opens `<public URL>/verify-email#token=...`, works once for 24 hours and is redeemed like any other confirmation link (see [confirm an email address](#confirm-an-email-address)); a lost link is sent again with `POST /api/v1/auth/verify-email/resend`
- Accounts that are still unconfirmed after 24 hours are removed by the `sessions.cleanup` job, which frees the name and address again
- Each address is sent at most 3 registration emails per 30 minutes and each client address is limited to a short burst of requests; surplus requests for an address are dropped without changing the answer. If SMTP stops being verified, requests are still answered with `202` but no account is created

## Reset a forgotten password

`POST /api/v1/auth/forgot` with an email address sends a reset link to that address when it belongs to an enabled account with a confirmed address. The link opens `<public URL>/reset-password#token=...`, works once and expires after 30 minutes. Using it sets the new password, signs the account out everywhere and still asks for the second factor at the next sign-in.

The answer is always the same `202`, whether or not the address has an account, so nobody can use the form to find out who has one. Each address gets at most 3 reset emails per 30 minutes, and each client address is limited to a short burst of requests. Without verified SMTP nothing is sent and the answer is the same.

If email does not work, an admin with `user.manage` can hand over a link instead: `POST /api/v1/users/<id>/password-reset` returns a one-time link, valid for one hour and shown once, and signs the account out everywhere. On the server host, `gw-server admin reset-password` does the same without the web UI; see [recover access](#recover-access-from-the-server-host).

## Invite people

Holders of `user.manage` invite an address with `POST /api/v1/invitations`, naming the global roles the new account receives. Invitations need verified SMTP: until then the request fails with `409 smtp_not_ready`.

- You can only invite with roles whose permissions you hold yourself, and only an Admin can invite with the Admin role; otherwise the server refuses with `403 grant_exceeds_actor`. The check runs again when the invitation is accepted, against what the inviter holds by then. Like other changes to roles, inviting asks for a fresh second factor when your session has one
- The email holds a link to `<public URL>/accept-invitation#token=...` that works once for 7 days. The invited person chooses a username and password, which creates the account with a confirmed address
- `GET /api/v1/invitations` lists pending invitations (never the link), `POST /api/v1/invitations/<id>/resend` sends a new link and ends the old one, and `DELETE /api/v1/invitations/<id>` revokes the invitation
- An address can have one pending invitation, and an address that already has an account cannot be invited

In the web interface, **Admin > Users** does the same: **Invite user** takes the address and roles, and pending invitations can be resent, renewed or revoked. **Reset password** on an account emails a link or shows a one-time link; see [administer the server](admin.md#users).

## Change your display name

Open **Account** and edit the **Display name**, then **Save**. It is 1 to 64 characters without control characters; spaces around it are removed. Other people see it next to your servers and in the lists used to share a host, server or profile. Your username does not change. Each change is written to the [audit log](audit.md) as `user.display_name_change`. `PATCH /api/v1/me/profile` with `{"display_name": "..."}` does the same.

## Display options

**Account > Preferences** has two display options besides the theme. **Density** set to Compact tightens the spacing of every page. **Time zone** shows every date and time in the chosen zone instead of the browser's; leave it on Browser default to follow the browser. Both are saved with **Save** and follow you to other browsers.

## Change your email address

`POST /api/v1/me/email` with the new address and your current password sends a confirmation link to the new address. Your account keeps its current address until the link is used; then the address changes, your other sessions end and the old address receives a notice. The request needs verified SMTP, and the answer does not depend on whether another account already uses the new address.

## Recover access from the server host

`gw-server admin` commands change accounts directly in the database. Run them on the server host, as a user that can read the config file and the data directory. They work while the server is running or stopped.

Every command signs the account out of all its sessions and writes an audit line with actor `local-cli` to standard error and to the [audit log](audit.md).

Pass `--config <path>` when the config file is not in its default location.

When IP rules refuse your address rather than your account, use `gw-server ip-rules` instead; see [IP rules](security.md#recover-access-from-the-server-host).

### Reset a password

Print a one-time reset link, valid for one hour:

```bash
gw-server admin reset-password --user <username>
```

Open the link in a browser and choose a new password. Without `http.public_url` the command prints the path and token to open on your server's address instead.

Or set the password directly, reading it from standard input so it never appears in the process list or shell history:

```bash
gw-server admin reset-password --user <username> --password-stdin < <file-with-password>
```

### Reset the second factor

```bash
gw-server admin reset-mfa --user <username>
```

This removes the account's authenticator and recovery codes and signs it out everywhere. The next sign-in needs only the password. See [second factor](security.md#second-factor) for resetting it from the web UI instead

### Re-enable a disabled account

```bash
gw-server admin enable --user <username>
```

### Issue a new setup token

When no enabled account holds the Admin role, for example after restoring an old database, issue a new setup token and create a new admin in the web UI. Gameweaver itself refuses to disable or demote the last enabled Admin:

```bash
gw-server admin setup-token
```

The command refuses while any enabled account holds the Admin role; reset that account's password or re-enable it instead.

### Run the commands in Docker

```bash
docker exec -i <container> gw-server admin reset-password --user <username>
```

### Run the commands on Windows

In an elevated PowerShell:

```powershell
gw-server admin reset-password --user <username>
```

## Who can recover accounts

Host access is the trust boundary. Anyone who can run `gw-server admin` with read access to the config file and write access to the database and data directory can take over any account, including admins. Protect the server host, the data directory and the key-encryption key as you would the admin password. See [security](security.md).

Back to the [user guide](README.md).
