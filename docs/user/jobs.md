# Background jobs

Audience: people who run a Gameweaver server

The server does housekeeping in background jobs. **Admin > Jobs** needs `jobs.manage`

The list shows each job with its schedule and last run, and the stage and progress of a running one. **Search jobs** narrows it

## Run a job now

1. Open **Admin > Jobs**
2. Choose **Run now** on the job

The page of the new run opens. A job never runs twice at once

## See what a job did

1. Open **Admin > Jobs** and choose the name of a job
2. **Run history** lists its runs with result, time taken and who or what started them
3. Choose the start time of a run

The date under **Last run** on the list opens that run directly

A run page updates while the job works and shows:

| Part | Content |
| --- | --- |
| Progress | What the job is busy with and how far it is. A bar that only moves means the job does not know how much there is |
| Result | How an ended run went, with the error of a failed one |
| Details | When it started and ended, how long it took and who started it |
| Counts | What the job counted, when it counts anything |
| Log | What the job reported. Filter it by **Level**, search it or download it |

The log follows new lines. Scroll up to stop that, and choose **Jump to latest** to follow again. A very long log is shortened in the middle, and the page says how many lines are missing

Run history is kept for 30 days. A link to a removed run says **Run not found**

## Cancel a run

1. Open the running run
2. Choose **Cancel run** and confirm

The job is asked to stop and is ended after 10 seconds if it does not. What it already did stays

Accounts with `game.manage` but without `jobs.manage` can open runs of the jobs that keep the game catalog, such as the Steam sync, but cannot cancel them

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
GET   /api/v1/jobs/{name}/runs
GET   /api/v1/jobs/runs/{id}
GET   /api/v1/jobs/runs/{id}/log
POST  /api/v1/jobs/runs/{id}/cancel
```

`PATCH` takes `enabled` and `schedule` (`null` restores the default)

Back to the [user guide](README.md)
