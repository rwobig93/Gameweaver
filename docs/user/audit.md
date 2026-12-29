# Audit log

Audience: people who run a Gameweaver server

The audit log records who did what, from where and with what result. Reading it needs `audit.read`. Nobody can change it through the server

## Find an event

1. Open **Admin > Audit**
2. Fill in **Actor**, **Action**, **Target type**, **Target id**, **Request id**, **Outcome** or a date range
3. Choose **Apply filters**
4. Read **Summary** in the list, or choose **Open** on an event to see the changed values

![Audit event showing a setting before and after a change](../images/screenshots/admin-audit.png)

**Load older events** goes back in time. The filters are part of the address, so you can share a view

**Export CSV** downloads the matching events, at most the newest 5,000

## Look up an error

1. Copy the request id from the error message
2. Open **Admin > Troubleshooting**, paste it and choose **Look up**

Only requests that changed something or were refused are recorded. For the rest, search the server log for the id, for example `journalctl -u gw-server | grep <id>`

## What is recorded

Sign-ins, account, role and grant changes, host, server, file, console and schedule actions, and refused requests. Commands run with `gw-server` on the host appear with actor `local-cli`

**Summary** says in one sentence what was done, for example "changed name and memory of server Alpha". It names the object and the changed fields, and shows values only where they help, such as port numbers, backup schedules and IP rules. Passwords, tokens and other secrets show as `[redacted]`. File contents are never recorded. For a console or RCON command, **Summary** shows the first word only, or "a command" when that word could be a password; the event details hold the whole command, with values that look like passwords hidden. Older entries keep the text they were stored with

| Area | Action names start with |
| --- | --- |
| Sign-in | `auth.` |
| Accounts and second factor | `user.`, `mfa.` |
| Roles and grants | `role.`, `grant.` |
| IP rules | `ip_rule.` |
| Hosts | `host.`, `update.` |
| Servers and schedules | `server.`, `command.`, `woven.` |
| Cleanup | `audit.purge` |

## How long it is kept

365 days by default. Change **Audit retention days**, or set it to 0 to keep everything. See [configuration](configuration.md)

Under extreme load some routine entries can be skipped, but refusals and account changes are not. The server log has every entry under `gw_audit`

## API

`GET /api/v1/audit` returns the newest first. Filters: `actor`, `action`, `target_type`, `target_id`, `request_id`, `outcome` (`success`, `denied`, `error`), `from` and `to` (UTC), `limit` (1 to 200) and `cursor` for the next page

Back to the [user guide](README.md)
