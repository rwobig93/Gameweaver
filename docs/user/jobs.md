# Background jobs

Audience: people who run a Gameweaver server

The server does housekeeping in background jobs. **Admin > Jobs** needs `jobs.manage`

## Run a job now

1. Open **Admin > Jobs**
2. Choose **Run now** on the job

**Last run** shows how it ended. A job never runs twice at once

## Change when a job runs

1. Choose **Schedule** on the job
2. Enter the new schedule and choose **Save**, or **Restore default**

| Text | Meaning |
| --- | --- |
| `every 15m` | Repeat 15 minutes after the last run; `s`, `m`, `h`, `d`, from 10 seconds to 30 days |
| `daily 04:30` | Every day at 04:30 |
| `cron 0 3 * * 1` | Five-field cron expression |

Times use the **Timezone** setting

## Turn a job off

Use its **Enabled** switch. You can still run it by hand

## Jobs you may want to know

| Job | When | Does |
| --- | --- | --- |
| Session and token cleanup | every 15 minutes | Removes expired sessions, links and unconfirmed registrations, and API tokens that expired or were revoked over 90 days ago |
| Job history cleanup | daily | Removes run history older than 30 days |
| Audit event cleanup | daily | Removes old [audit](audit.md) entries |
| Notification cleanup | daily | Removes notifications older than 90 days |
| Requeue expired commands | every 15 seconds | Retries or expires [activities](activity.md) of quiet hosts |

The page lists every job with its default schedule. Daily jobs run at the **Daily time** setting; see [configuration](configuration.md#background-jobs)

## API

```text
GET   /api/v1/jobs
POST  /api/v1/jobs/{name}/run
PATCH /api/v1/jobs/{name}
```

`PATCH` takes `enabled` and `schedule` (`null` restores the default)

Back to the [user guide](README.md)
