# Administer the server

Audience: people who install and run Gameweaver.

This page covers the server's own administration. It currently describes background jobs.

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

Back to the [user guide](README.md).
