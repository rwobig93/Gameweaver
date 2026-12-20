# Audit log

Audience: people who install and run Gameweaver.

The server keeps an append-only record of security-relevant and state-changing actions: who did what, to what, from where and with what result. Only holders of the `audit.read` permission can read it, and nobody can edit or delete entries through the server.

## What is recorded

Each entry has:

- the time, the actor (an account, a service account, a Woven host, the server itself or the recovery command line) and the actor's address
- an action name such as `role.create`, the target it affected and the request id, which also appears in the server log
- an outcome: `success`, `denied` or `error`
- a short summary and, for edits, the fields that changed with their old and new values

Secrets never appear. Passwords, hashes, tokens, RCON passwords and other sealed values are shown as `[redacted]`, and only when they changed. Control characters in names and summaries are escaped.

These actions are recorded:

| Area | Actions |
| --- | --- |
| Sign-in | `auth.login`, `auth.logout`, `auth.logout_all`, `auth.setup`, `auth.setup_token`, `auth.password_forgot`, `auth.verification_resend`, `auth.register` |
| Accounts | `user.password_change`, `user.password_set`, `user.password_reset_issued`, `user.password_reset`, `user.disable`, `user.enable`, `user.email_verify`, `user.email_change_request`, `user.email_change`, `user.invite`, `user.invite_resend`, `user.invite_revoke`, `user.invite_accept` |
| Second factor | `mfa.enroll_begin`, `mfa.enable`, `mfa.verify`, `mfa.recovery_code_used`, `mfa.recovery_codes`, `mfa.disable`, `mfa.reset`, `mfa.stepup` (refused for want of a fresh code) |
| Roles | `role.create`, `role.update`, `role.require_mfa`, `role.delete`, `role.assign`, `role.unassign` |
| Grants | `grant.create`, `grant.delete`, `grant.owner_transfer` |
| IP rules | `ip_rule.create`, `ip_rule.delete`, `ip_rule.auto_block` (recorded with the system actor `ip-autoblock` and the blocked address), `ip_rule.clear` (from `gw-server ip-rules clear`) |
| Hosts | `host.enroll_token_create`, `host.enroll` (recorded with the new host as the actor; refused attempts are anonymous), `host.install_download` (a first-install download from the Woven bundle, on behalf of the token creator; the cap being reached is recorded once as denied), `host.installer_download` (a signed-in installer download), `host.woven_update` (a Woven update pushed to the host, with the version, the source `server`, `release` or `release_fallback`, and reason `auto_update` for automatic pushes by the system actor), `update.woven_auto_rollout_resume`, `update.woven_auto_rollout_cancel`, `host.cert_renew`, `host.disable`, `host.delete` |
| Server schedules | `server.schedule.create`, `server.schedule.update`, `server.schedule.delete`, `server.schedule.run` (each run, recorded with the server itself as the actor, with its outcome), `server.schedule.disable` (the server itself switches a schedule off when its account lost the permissions of the action or no longer exists) |
| Activities | `command.enqueue` (mutating activities and cancellations), `command.cancel`, `command.steam_guard` (refused for anyone but the starter or the Steam account's owner), `woven.command_rejected` and `woven.server_state_rejected` (a host answering for another host's activity or server) |
| Refusals | `authz.denied` for a request the caller's permissions do not allow, and the refused variant of the actions above |
| Housekeeping | `audit.purge` when retention deletes old entries |

Actions run with `gw-server admin ...` or `gw-server ip-rules ...` on the host are recorded with actor `local-cli` straight into the database, even when the server is stopped.

## Read the log

`GET /api/v1/audit` returns the newest entries first. Filters, all optional:

| Parameter | Matches |
| --- | --- |
| `actor` | the actor's id or display name |
| `action` | one action name |
| `target_type`, `target_id` | the affected entity |
| `request_id` | the request id quoted in an error message |
| `outcome` | `success`, `denied` or `error` |
| `from`, `to` | a time range in UTC, `from` inclusive and `to` exclusive, for example `2026-12-18T00:00:00Z` |
| `limit` | entries per page, 1 to 200, default 50 |
| `cursor` | the `next_cursor` of the previous page |

The response holds `items` and `next_cursor`, which is absent on the last page.

## Browse the log in the web interface

**Admin > Audit** (needs `audit.read`) shows the same entries with filters for actor, action, target, request id, outcome and a date range. The filters are kept in the address, so you can share a filtered view. **Open** shows everything about one entry, including a table of the fields that changed with their old and new values. **Load older events** pages back in time. **Export CSV** downloads the entries matching the current filters, at most the newest 5,000; the file starts any text that a spreadsheet could read as a formula with an apostrophe.

## Look up a request id

When an error message ends with a request id, paste it into **Admin > Troubleshooting** to see the audit entries of that request. Only requests that changed something or were refused are audited, so a request that only read data has no entry. The page does not show log files; to see everything the server logged for the request, search the server's log output for the id (for example `journalctl -u gw-server | grep <id>` on Linux).


## Retention

Entries older than `audit.retention_days` (default 365) are deleted automatically by the `audit.retention` job, which runs daily at `jobs.daily_time` and can be started by hand from the jobs page. Set it to `0` to keep everything. See [configuration](configuration.md).

When the server is under extreme load, routine entries can be dropped before they are stored; refusals and account, role and grant changes are not. The server log carries every entry as well, under the `gw_audit` target.

Back to the [user guide](README.md).
