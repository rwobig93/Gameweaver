# Manage accounts

Audience: people who install and run Gameweaver

This page shows how to add and manage accounts, change your own and get back in when nobody can sign in. The first admin is created during [setup](getting-started.md#create-the-first-admin)

Emails need [email](email.md) to be set up and verified

## Invite people

1. Open **Admin > Users** (needs `user.manage`)
2. Choose **Invite user**
3. Enter the email address, pick roles and choose **Send invitation**

The link works once for 7 days. Under **Pending invitations** you can **Resend**, **Renew** or **Revoke**

You can give only roles whose permissions you hold, and only an admin can invite an admin

## Manage a user

Open **Admin > Users**, find the account (filter by **Status**, **Type** or **Role**) and open it

| To | Do this |
| --- | --- |
| Change roles | Tick or untick them under **Roles** |
| Reset the password | **Reset password**, then **Email a reset link** (30 minutes) or **Show a link once** (1 hour) |
| Reset the second factor | **Reset MFA** |
| Block the account | **Disable account**. This ends its sessions and tokens |
| Unblock it | **Enable account**. Old tokens stay revoked |

**Show a link once** signs the account out at once. Hand the link over privately

An account with more permissions than you is read-only. You cannot disable your own account or the last admin

## Create a service account

A service account is for scripts. It has no password and uses API tokens

1. Open **Admin > Users** and choose **New service account**
2. Open it and give it a role
3. Under **Issue a token**, name it, pick scopes and choose **Issue token**
4. Copy the token, tick the box and choose **Done**. It is not shown again

## Let people register

1. Open **Admin > Settings**
2. Under **Danger zone**, turn on **Allow self-registration** and choose **Apply danger zone changes**

Only an admin can, and email must be verified. The sign-in page then shows **Create an account**. New accounts have no roles and cannot sign in until they confirm their email within 24 hours. Registration is closed while sign-in is [provider only](sso.md#use-sso-only-mode)

## Reset a forgotten password

1. On the sign-in page, choose **Forgot your password?**
2. Enter your email address and choose **Send reset link**

The link works once for 30 minutes. It goes only to a confirmed address of an enabled account, and the page answers the same either way. Your second factor still applies

## Change your profile

Open **Account**:

- Edit **Display name** and choose **Save**. Other people see it next to your servers. Your username does not change
- Add or remove your [avatar](themes.md#avatar)

## Change display options

Open **Account > Preferences**:

- **Density** - Comfortable or Compact
- **Time zone** - the browser's zone, or one you pick
- **Navigation expanded** - show labels in the side navigation

Choose **Save**. The settings follow you to other browsers

## Change your email address

There is no field for this yet. Send `POST /api/v1/me/email` with the new address and your password. The address changes when you open the link sent to it, your other sessions end and the old address is told

## Confirm your email address

Open the link in the email. It works for 24 hours. An unconfirmed account gets no password reset emails. To get a new link, send `POST /api/v1/auth/verify-email/resend` with your address

## Recover access from the server host

Run these on the server host as a user that can read the config and data files. Add `--config <path>` if your config file is elsewhere. Each command signs the account out everywhere and is [audited](audit.md)

If IP rules block your address, see [recover access](security.md#recover-access-from-the-server-host) instead

### Reset a password

```bash
gw-server admin reset-password --user <username>
```

Open the printed link within one hour. To set the password directly:

```bash
gw-server admin reset-password --user <username> --password-stdin < <file-with-password>
```

### Reset the second factor

```bash
gw-server admin reset-mfa --user <username>
```

### Re-enable an account

```bash
gw-server admin enable --user <username>
```

### Issue a new setup token

When no enabled account is an admin, get a new setup token and use it in the web page:

```bash
gw-server admin setup-token
```

### Docker and Windows

In Docker, start the command with `docker exec -i <container>`. On Windows, use an elevated PowerShell

Anyone who can run these commands can take over any account, so protect the server host

## API

| Call | Purpose |
| --- | --- |
| `GET /api/v1/users`, `GET /api/v1/users/<id>` | List and read (`q`, `filter[role]`, `filter[status]`, `filter[kind]`) |
| `POST /api/v1/users/<id>/disable`, `.../enable` | Disable or enable |
| `POST /api/v1/users/<id>/password-reset` | One-time link |
| `DELETE /api/v1/users/<id>/mfa` | Reset the second factor |
| `GET`, `POST /api/v1/invitations` | List and invite |
| `POST /api/v1/invitations/<id>/resend`, `DELETE /api/v1/invitations/<id>` | Resend or revoke |
| `POST /api/v1/auth/forgot`, `.../register` | Request a reset, register |
| `PATCH /api/v1/me/profile` | `{"display_name": "..."}` |

See also [service account routes](api.md#service-accounts)

Back to the [user guide](README.md)
