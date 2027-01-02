# Realtime: event bus, browser WebSocket and notifications

Audience: developers and coding agents adding live updates or notifications.

The server pushes changes to the web UI over one WebSocket per browser tab. Features publish typed events on topics; the socket forwards them to subscribers allowed to see the topic. Clients that fall behind or reconnect refetch over REST.

## Where things live

| Path | Purpose |
| --- | --- |
| `crates/gw-protocol/src/browser.rs` | Wire types of the socket and the notification views; TypeScript is generated into `web/src/lib/protocol/gen/browser/` by `cargo test -p gw-protocol` |
| `crates/gw-server/src/events/bus.rs` | `EventBus`: a broadcast channel per topic, a sequence number per topic, a replay buffer |
| `crates/gw-server/src/events/topics.rs` | Topic registry and the access rule of each topic (append-only) |
| `crates/gw-server/src/ws/browser.rs` | `GET /api/ws`, the per-connection loop |
| `crates/gw-server/src/ws/mod.rs` | `SocketLimits` and `SocketHub` (connection caps) |
| `crates/gw-server/src/notifications/` | `Notifier`, validation and the retention job |
| `crates/gw-server/src/api/notifications.rs` | REST routes for the signed-in user's notifications |
| `crates/gw-server/src/api/notification_channels.rs` | Channel administration, personal channels and the caller's email opt-ins |

## Topics

<!-- sync:topics -->

| Key | Who may subscribe |
| --- | --- |
| `server:{id}` | Whoever can view the server (`server.view` globally, on the server or on its host) |
| `host:{id}` | Whoever can view the host (`host.view`) |
| `console:{id}` and `console:{id}:{step}` | Holders of `server.console.read` globally, on the server or on its host; carries `console_lines` and `console_gap`. The primary launch step uses `console:{id}`, other steps the suffixed key |
| `game:{id}` | Holders of `game.view`; carries `game_version` when a version check finds a new build |
| `settings` | Holders of `settings.manage`; carries `settings_changed` with the changed keys, never values |
| `jobs` | Holders of `jobs.manage`; carries `job_run` when a run starts, goes on to another stage or ends, and `activity` of every server and host, as far as the activity list of the account shows it |
| `job:{run_id}` | Holders of `jobs.manage`, and of `game.manage` for the jobs that keep the game catalog (`Job::audience`); carries `job_run` and `job_log` of one run |
| `notifications:{user_id}` | Only that account, Admins included |
| `system` | Any signed-in, enabled account; carries `update_status_changed` with the phase of a server self-update (holders of `system.update` then read `GET /api/v1/updates/status`) |

<!-- /sync:topics -->

To add a topic, append one `TopicSpec` to `TOPICS` in `topics.rs`, add a constructor on `Topic` if code publishes to it, and add a variant to `EventPayload` in the protocol crate. Payloads contain only what every permitted subscriber may see; subscribers are authorized per topic, never per field. The one exception is `activity` on `jobs` and on the topic of a removed server: there is no server to authorize against, so the socket leaves out what the activity list would not show (`Identity::may_read` in `ws/browser.rs`). Payloads over 32 KiB serialized are refused by `publish`.

Publish with `state.events.publish(&Topic::server(&id), payload)`. Publishing never blocks and never waits for subscribers.

### Job runs

`job_run {run}` is the whole state of a run: outcome, stage, `done` of `total`, message, counters and the number of log lines. `job_log {lines}` holds new log lines, numbered from 1 per run; a long report is split over several events. Both are published at most once a second and only after they are in the database.

`job:{run_id}` exists from its first subscriber on (`EventBus::publish_known`), so runs that nobody looks at hold no buffer. A client therefore subscribes first and reads the run and its log over REST (`GET /api/v1/jobs/runs/{id}` and `/log?after=`) once `subscribed` arrives. Lines it gets twice have the same number. Every gap in the numbers is filled with `/log?after=`; numbers that are missing there too were left out of a long log.

## Socket protocol

The client connects to `/api/ws` with its session cookie and the page's `Origin`. Messages are JSON text frames of at most 64 KiB, tagged by `type`.

| Client sends | Meaning |
| --- | --- |
| `subscribe {topic, since_seq?, epoch?}` | Start receiving a topic, optionally resuming |
| `unsubscribe {topic}` | Stop receiving it |
| `ping` | Keep the connection alive |

| Server sends | Meaning |
| --- | --- |
| `subscribed {topic, seq, epoch}` | Active; `seq` is the topic's latest sequence number |
| `event {topic, seq, payload}` | One event; `seq` rises by one per event on the topic |
| `resync_required {topic, seq}` | Events were missed or cannot be replayed; refetch over REST, then continue with events after `seq` |
| `unsubscribed {topic, reason}` | The server ended the subscription because access was withdrawn |
| `error {code, message, topic?}` | Refused or malformed request; the connection stays open |
| `pong` | Answer to `ping` |

### Resume and resync

The client remembers the last `seq` and the `epoch` per topic. On reconnect it subscribes with `since_seq` and `epoch`. The server replays the events after `since_seq` when its replay buffer (the last 256 events per topic) still holds them. It answers `resync_required` when the gap is larger, when the sequence is ahead of the topic, or when the epoch differs (the server restarted and sequence numbers restarted). A subscriber that cannot keep up gets the same message: skipped events are never buffered, the topic's tail becomes the new position, and the client refetches.

### Limits

| Limit | Value |
| --- | --- |
| Message and frame size | 64 KiB |
| Subscriptions per connection | 64 |
| Inbound rate | Burst of 128 messages, 32 per second sustained, then closed with 4429 |
| Idle | 60 seconds without any message, then closed with 4408 |
| Queue between bus and socket | 64 events; the bus ring keeps 1024 events per topic |
| Write timeout | 15 seconds for one message |
| Connections | 1024 in total, 16 per account (HTTP 429 above that) |

Close codes: 1001 server stopping, 1008 protocol violation (binary frames), 4401 session ended, 4403 second factor outstanding (the session stays signed in; finish MFA over HTTP, then reconnect), 4408 idle, 4429 rate limited. The numbers are in `gw_protocol::browser::close_code`.

## Authentication and authorization

- The upgrade is an authenticated route (`Policy::Authenticated`) and takes the session from the cookie only; a session id in the URL is never read.
- The upgrade passes the same second-factor gate as every HTTP route. The periodic session check and every access change for the account evaluate it again, so a role that starts requiring MFA closes open sockets with 4403 without ending the session.
- Browsers send cookies on cross-site WebSocket handshakes and cannot add the CSRF header, so `Origin` must be present and equal the origin of `http.public_url` (or the `Host` when no public URL is set). Anything else is 403.
- Each `subscribe` is authorized against the topic's access rule. A topic that does not exist for the caller and one that is forbidden give the same `error forbidden`, so ids reveal nothing.
- Every event is authorized again at delivery through the grant cache, so a change that was just made applies to the next event.

## Live role and grant changes

Changing roles or grants never signs anyone out and never publishes a session revocation. The grant cache announces every invalidation on a change feed (`GrantCache::subscribe`); every open socket of the affected account (or every socket, for role changes) re-authorizes all its subscriptions at once. Topics the account may no longer receive end with `unsubscribed`, the rest keep flowing, and re-subscribing works as soon as access returns.

A change made by another component or process calls `EventBus::access_changed(&cache, &Invalidation::...)`, which invalidates the cache and wakes the sockets the same way. A change written to the database by another process without that call is found by the periodic check (every 15 seconds) once the cached grants expire (at most 30 seconds).

The periodic check (address rules, session, second factor, every subscription) runs in its own task; the socket loop only starts it each interval and applies its verdicts when it finishes. A check slower than the interval therefore never delays pings or other client frames, and at most one check runs at a time. A result for a session id that rotated meanwhile is dropped, and a subscription replaced meanwhile keeps the authorization it was made with. Revocations and address-rule closes are found within one interval plus the time one check takes; a revocation made in this process closes the socket at once through the session feed. `SocketLimits::recheck_stall` adds a delay to every check so tests can slow it.

## Session binding

A socket is bound to its session. Sign-out, sign-out-everywhere, password change and account disable publish on `SessionHub` and close the socket with 4401 within a moment; a rotated session id moves the socket to the new id. A check that finds the session gone waits up to 0.5 seconds for the notice of a rotation it outran, then checks again under the new id, and closes with 4401 only if the session is still gone. Revocations made in another process (the recovery CLI, another instance) never reach `SessionHub`, so each socket also re-checks its session every 15 seconds without counting that as session activity.

## Notifications

`state.notifier()?.notify(NewNotification::new(user_id, level, title).body(..).link("/servers/<id>"))` stores a notification and pushes it on `notifications:{user_id}`. Titles are 1 to 200 characters, bodies up to 2000, and links must be in-app paths starting with a single `/`.

| Route | Purpose |
| --- | --- |
| `GET /api/v1/notifications?unread=&limit=&before=` | Newest first; `limit` defaults to 50 and is capped at 200; pass `next_before` as `before` for the next page |
| `POST /api/v1/notifications/{id}/read` | Mark one read; another account's id is 404 |
| `POST /api/v1/notifications/read-all` | Mark all read; returns `{marked}` |

Marking read also publishes `notification_read` or `notifications_read_all` so other tabs update. The `notifications.retention` job deletes notifications older than 90 days.

## Tests

`crates/gw-server/tests/it/ws_browser.rs` runs a real listener on 127.0.0.1 with a tokio-tungstenite client (`tests/support/ws.rs`). `tests/it/notifications_api.rs` covers the REST routes with the shared authorization helper.

## Notification channels

`state.dispatcher()?.dispatch(&NotifyEvent { kind, level, title, body, link }, &recipients)` is how a feature announces something people may want to hear about. `EventKind` (`notifications/event.rs`) lists the event types: `server_crashed`, `server_stalled`, `update_available`, `backup_failed`, `host_offline`, `activity_failed`. One call does three things, each best effort and logged on failure:

| Part | What happens |
| --- | --- |
| In-app | A notification for each recipient through the `Notifier`, always |
| Email | For each recipient subscribed to the event type with a verified address, an `Outgoing` of `Template::Notification` is queued in the email outbox (`email_channel.rs`); nothing is queued until the SMTP status is verified. The link uses `http.public_url` inside the template, never a request header |
| Channels | One `notification_deliveries` row per enabled channel whose `events` list holds the type; the queue holds at most 1,000 waiting rows and drops further events with a warning |

Producers decide the recipients through `Recipients::server(&GameServerRow)` or `Recipients::host(&HostRow)` (`notifications/audience.rs`), reading owner and watches at dispatch time: the entity owner (always, no row needed), plus the enabled accounts in `server_watches` or `host_watches` that still hold `server.view` on the server or `host.view` on the host (`EffectiveGrants`, so a watcher who lost access, or a non-watching admin or grantee, gets nothing), deduplicated, disabled accounts dropped. Administrators are not added; they get an entity event only by watching it or through an instance-wide channel. The resulting `Audience` carries `recipients` and `owners`; `Audience::announce` calls `Dispatcher::dispatch_owned(event, recipients, owners)`. `dispatch` (no owners) is for events without an owner, such as `update_available`.

Channels with no `owner_id` are instance-wide and receive every event of their types. A personal channel (`owner_id` set) is queued only when its owner is in `owners`, which the producer reads from the entity at dispatch time, so an ownership transfer moves future events; personal channels cannot subscribe to `update_available` (`EventKind::has_entity_owner`).

| Producer | Where | Fires |
| --- | --- | --- |
| `server_crashed` | `servers/events.rs` `notify_failure` (`Recipients::server`: owner plus watchers who can still view) | On the transition into `crashed` or `failed`, throttled to once per server per 10 minutes |
| `backup_failed` | `servers/backups.rs` `announce_failure` (`Recipients::server`, as for crashes) | When `BackupRepo::finish` moves a pending backup to `failed`, so once per backup. Also, as a warning (`announce_deduplicated`), when it moves one to `ready` that left out files with the reason `deduplicated` |
| `host_offline` | `hosts/offline.rs` `HostOfflineNotices` (`Recipients::host`: owner plus watchers who can still see the host; started in `main` after the email service) | When a session ends and the host has not returned within the 2 minute grace; shutdown, revoke and server-requested disconnects are not announced; once per loss |
| `update_available` | `updates/self_update.rs` | Per release, to `system.update` holders |

`server_stalled` and `activity_failed` have no producer yet.

`DeliveryWorker` (`delivery.rs`, started in `main`, joined at shutdown) polls every 5 seconds, claims due rows with a 2 minute lease, applies a per-channel limit of 30 sends a minute (a held-back row waits without using an attempt), opens the sealed destination and sends through `state.oidc.client(settings)`, the SSRF-guarded client whose allowlist follows `net.allowed_private_hosts` and which follows no redirects. A timeout, connection error, 408, 425, 429 or 5xx retries after 30 s, 60 s and 120 s (four attempts); other errors fail at once. The outcome of each attempt is stored on the channel (`last_status`, a short error without URL, headers or body). The `notifications.retention` job also deletes sent deliveries after 7 days and failed ones after 30.

`webhook.rs` sends a webhook body built in `templates.rs` with `X-Gameweaver-Signature: sha256=<hex>` (HMAC-SHA-256 of `<timestamp>.<body>` under the channel secret, computed with `aws-lc-rs`), `X-Gameweaver-Timestamp`, `X-Gameweaver-Event` and `X-Gameweaver-Delivery`; Discord gets one embed with `allowed_mentions.parse` empty and clipped title and description. Variables only enter JSON through the serializer. A Discord URL must be on `discord.com`, `discordapp.com`, `canary.discord.com` or `ptb.discord.com` (or a listed host) with a path under `/api/webhooks/`.

| Route | Purpose |
| --- | --- |
| `GET`, `POST /api/v1/admin/notification-channels` | List with delivery status; create (`settings.manage`) |
| `PATCH`, `DELETE /api/v1/admin/notification-channels/{id}` | Change (a new URL or secret reseals the destination) or delete with its queued deliveries |
| `POST /api/v1/admin/notification-channels/{id}/test` | Send a test message now and record the outcome; 10 per 10 minutes per account |
| `GET`, `POST /api/v1/me/notification-channels` | The caller's personal channels; create needs the caller to own a server or host and caps at 10 per account |
| `PATCH`, `DELETE /api/v1/me/notification-channels/{id}`, `POST .../{id}/test` | Same operations on a personal channel; another account's id is 404 (`row_owned`) |
| `GET`, `PUT /api/v1/me/notification-preferences` | The event types and the caller's email opt-ins; `PUT {email: [ids]}` replaces them |

Personal channels reuse `ChannelService` with `owner_id` set: `row_owned` answers 404 for a channel of another account, the per-account cap is `MAX_OWNER_CHANNELS` (10) and creation needs `SqlNotificationChannelRepo::owns_entities`. The admin routes list every channel (`owner_id` in the view); on a personal channel they accept only `{enabled: false}` and delete, and refuse test with 403. Names stay unique across the installation (one `UNIQUE` index), so a taken name is a 409 even for another account's channel.

Create, update, delete and test are audited as `notification_channel.*`; the URL and secret are never returned or audited. Tests: `crates/gw-server/tests/it/notification_producers.rs` (crash, backup failure and host offline notify once per transition with a channel delivery each; owner always, watcher only while it can view, non-watching viewers and admins not at all, transfer moves the owner notice; personal channels receive only their owner's events, also after a transfer; another account's channel is a 404), `crates/gw-server/tests/it/notification_channels.rs` (signature verified independently, private addresses refused, retries with backoff, rate limit, email for verified subscribers only, authorization rows); the web side in `web/src/features/notifications/` (`NotificationBell`, `NotificationCenter`, `Preferences`, `ChannelsPage`, `JobToasts`) with `Notifications.test.tsx`.
