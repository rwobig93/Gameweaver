# Administer the server

Audience: people who install and run Gameweaver.

This page covers the server's own administration: users, roles, MFA step-up, the audit log, troubleshooting, settings, email, sign-in providers, banners and background jobs.

The **Admin** area has a row of links to the pages your account may open; a page you may not open answers like an unknown address. Settings, email, sign-in providers and IP rules need `settings.manage`; Users needs `user.manage`; Roles needs `role.manage`; Audit and Troubleshooting need `audit.read`; Jobs needs `jobs.manage`; Security is for Admins only.

## Users

**Admin > Users** lists every account with search and filters for status (active, disabled, pending), type (people or service accounts) and role. The filters are in the address, so a filtered view can be shared. Open an account to manage it:

- **Invite user** sends an email with a link to choose a username and password, with the roles you pick (Admin appears only for Admins). The button is off until email is verified; see [email](email.md). Pending invitations are listed below the table, where you can resend, renew an expired one or revoke it
- **Roles** - tick or untick roles. Admin appears only for Admins, and an account you cannot manage (it holds permissions you do not) is shown read-only. A refusal names its rule, for example `grant_exceeds_actor`, and `last_admin` when it would leave no enabled Admin
- **Reset password** - **Email a reset link** sends the account a link that works for 30 minutes; **Show a link once** signs the account out everywhere at once and shows a link that works for one hour, for when email does not work. The link is not shown again
- **Reset MFA** removes the authenticator and recovery codes and signs the account out everywhere
- **Disable account** signs the account out everywhere, revokes its API tokens and closes its open live connections; **Enable account** brings it back, without its old tokens. You cannot disable your own account
- **New service account** creates an account for automation. On its page, give it a role and issue API tokens: the token is shown once with its warnings, and stays on screen until you tick that you copied it. A token that covers every permission is marked **Full admin access**; prefer a few scopes

The same data is available at `GET /api/v1/users` (with `q`, `sort`, `page` and `filter[role]`, `filter[status]`, `filter[kind]`), `GET /api/v1/users/<id>`, `POST /api/v1/users/<id>/disable` and `POST /api/v1/users/<id>/enable`; all need `user.manage`.

Changes to users and roles ask for a code from your authenticator app when you have one set up and the **Users and roles** switch on the Security page is on. See [accounts](accounts.md) and [permissions](permissions.md).

## Roles

**Admin > Roles** lists built-in and custom roles. Open one to rename it, edit its description, tick the permissions it grants (grouped by area, from the permission catalogue) or delete it. You can only tick permissions you hold yourself. The Admin role holds every permission and cannot be edited; built-in roles cannot be renamed or deleted. Admins can switch on **Require MFA for holders of this role**: people holding it must enroll an authenticator app at their next request. It is off by default for every role, including Admin.

## Security

**Admin > Security** (Admins only) lists the groups of sensitive actions that ask for a fresh authenticator code: updates, users and roles (which also covers IP rules and the `security.*` settings), API tokens, stored secrets and hosts. Each group has a switch, on by default. A code stays fresh for 10 minutes. Step-up applies only to people who have MFA set up, so turning it on never locks anyone out; use **Require MFA** on a role to make enrollment mandatory. Changing a switch asks for a code as well.

## IP rules

**Admin > IP rules** shows your own address as the server sees it, lists the allow and deny rules with filters for action, source and status, and lists the addresses blocked automatically after repeated failed sign-ins with the time each block ends. **Add rule** takes an address or CIDR range, allow or deny, a reason and an optional expiry; **Remove** and **Unblock** take a rule away. A change that would block your own address shows a warning first and applies only when you confirm it again. See [IP rules](security.md#limit-which-addresses-can-reach-gameweaver) for how requests are decided and how to recover from the server host.

## Audit and troubleshooting

**Admin > Audit** and **Admin > Troubleshooting** are described in [audit](audit.md#browse-the-log-in-the-web-interface).

## Background jobs

The server runs housekeeping in the background, such as removing expired sessions. Accounts with the `jobs.manage` permission see these jobs, start one by hand, switch one off and change when it runs. Nobody else sees them, and there is no open dashboard.

### Built-in jobs

| Job | Default schedule | What it does |
| --- | --- | --- |
| `sessions.cleanup` | every 15 minutes | Removes expired and idle sessions, expired password reset tokens, expired email confirmation tokens and self-registered accounts still unconfirmed after 24 hours |
| `jobs.prune` | daily at `jobs.daily_time` | Deletes run history older than 30 days |
| `audit.retention` | daily at `jobs.daily_time` | Deletes audit entries older than `audit.retention_days` |
| `notifications.retention` | daily at `jobs.daily_time` | Deletes in-app notifications older than 90 days |
| `commands.lease_expiry` | every 15 seconds | Retries host activities whose host stopped reporting on them, or expires them when no attempts are left; see [activity](activity.md) |

### What the jobs page shows

**Admin > Jobs** lists every job. **Run now** starts a job and the page follows it until it ends; **Schedule** replaces the schedule or restores the default and shows the server's reason when it refuses the text.

For each job:

- **Schedule** - the schedule in effect and the default, with a marker when you changed it
- **Next run** - when the job runs next on this server
- **Last run** - start and end time, how it ended (`success`, `failed`, `timeout`, `cancelled` or `interrupted`), a short message, and whether the schedule or a person started it
- **Enabled** - a switch for the schedule; a disabled job can still be started by hand

A job never runs twice at once. Starting a job that is running is refused. When several server instances share one database, a lease keeps the job to one instance at a time.

### Schedule syntax

An override replaces the default schedule. Write it as one of:

| Text | Meaning |
| --- | --- |
| `every 15m` | Repeat 15 minutes after the previous run ended; `s`, `m`, `h` and `d` are accepted, from 10 seconds to 30 days |
| `daily 04:30` | Every day at 04:30 in the configured time zone |
| `cron 0 3 * * 1` | A five-field cron expression in the configured time zone |

Interval jobs wait up to 10 % longer than the interval so jobs do not start together. When clocks jump forward, a daily time that does not exist that day runs right after the gap. When clocks repeat an hour, the first occurrence runs.

### Change jobs through the API

```text
GET   /api/v1/jobs
POST  /api/v1/jobs/{name}/run
PATCH /api/v1/jobs/{name}
```

`PATCH` takes `enabled` (true or false) and `schedule` (text, or `null` to restore the default); at least one is required. Starting a job and changing a job are audited. Setting the daily time and the time zone is described in [configuration](configuration.md#background-jobs).

## Settings

Open **Admin** to reach the settings page. It needs the `settings.manage` permission; some settings also need the Admin role or another permission and show as read-only for everyone else.

![Admin settings](../images/screenshots/admin-settings.png)

Settings are grouped by topic: General, Authentication, Catalogue, Files, Jobs, Updates, Network and Data retention. Changes are saved only when you press **Save changes**, a failed save names the setting and the reason, and nothing is applied unless every change is valid. **Restore default** puts a setting back to its default on the next save. Leaving the page with unsaved changes asks first.

A setting forced by an environment variable (`GW_SETTING__<GROUP>__<NAME>`) is read-only and names the variable. Settings marked as needing a restart apply after the server restarts.

### Danger zone

Three settings are kept apart and each change asks for confirmation:

- `auth.sso_only` hides the local sign-in form. Make sure a provider works first: if providers stop working, Admins can still sign in locally at `/login?local=1`.
- `auth.registration_enabled` lets people create their own accounts and needs verified email.
- `net.allowed_private_hosts` lets the server contact private or loopback hosts on behalf of users.

## Email

**Admin > Email** (`/admin/email`) holds the SMTP settings. **Validate** checks the settings, the name lookup, the connection, encryption and sign-in without sending anything and names the stage that failed. **Send test email** saves your changes and sends a message to the address you enter. The settings count as verified once a test email was delivered; until then Admins see a banner, "Email is not set up - invitations and password reset are disabled". Changing a setting resets the status. The page also lists messages that failed to send.

Paste the relay's CA certificate when it uses a private certificate. **Trust all certificates** skips verification entirely and keeps a warning on while it is on.

More about email: [email](email.md). Alerts to a webhook or Discord channel are set up under **Notification channels**; see [notifications](notifications.md).

## Sign-in providers

**Admin > Sign-in providers** (`/admin/auth-providers`) lists, adds and edits OpenID Connect, Google, Discord and Spotify providers. The client secret is write-only: it is never shown again, and leaving the field empty keeps the saved one. The group to role mapping gives roles to members of a provider group at every sign-in. **Test login** opens the provider's sign-in in a new tab and reports when your sign-in worked. More about providers: [sso](sso.md).

## Banners

Two optional banners show above and below the page content for every signed-in account. Set them under **Banners** on the settings page: switch one on, pick a level (info, warning or error) and write the text in markdown. Only links (`https` and `mailto`), bold, italic, code, line breaks and paragraphs survive; everything else, including HTML, is shown as plain text or dropped. A banner holds at most 2048 bytes. Info banners can be dismissed for the rest of the browser session; warnings and errors cannot.

## Proxy warning

When a request arrives with `X-Forwarded-For` or `Forwarded` headers from an address that is not in `trusted_proxies`, Admins see a banner on every page: the reverse proxy's address is probably missing from `trusted_proxies`, so client addresses are wrong. Fix it as described in [reverse-proxy](reverse-proxy.md). The notice clears when the server restarts and returns the next time such a request arrives.

## Back up the application

Back up the database, which holds accounts, servers, runtime settings and the audit log, from the command line with `gw-server backup --out <file>`; it works while the server runs. Stop the server and run `gw-server restore --from <file> --yes` to restore it. The backup does not contain the config file or the key-encryption key: back them up separately. Details, including what a restore keeps and undoes, are in [updates](updates.md#back-up-and-restore-the-database). A browser upload is not part of this release.

## Update the server

**Admin > Updates** checks for releases, installs them and rolls them back; it needs the `system.update` permission. See [updates](updates.md#update-the-server-from-the-web-ui).

Back to the [user guide](README.md).
