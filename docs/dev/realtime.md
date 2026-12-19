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

## Topics

| Key | Who may subscribe |
| --- | --- |
| `server:{id}` | Whoever can view the server (`server.view` globally, on the server or on its host) |
| `host:{id}` | Whoever can view the host (`host.view`) |
| `console:{id}` | Holders of `server.console.read` globally, on the server or on its host; carries `console_lines` and `console_gap` |
| `jobs` | Holders of `jobs.manage` |
| `notifications:{user_id}` | Only that account, Admins included |
| `system` | Any signed-in, enabled account |

To add a topic, append one `TopicSpec` to `TOPICS` in `topics.rs`, add a constructor on `Topic` if code publishes to it, and add a variant to `EventPayload` in the protocol crate. Payloads contain only what every permitted subscriber may see; subscribers are authorized per topic, never per field. Payloads over 32 KiB serialized are refused by `publish`.

Publish with `state.events.publish(&Topic::server(&id), payload)`. Publishing never blocks and never waits for subscribers.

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

## Session binding

A socket is bound to its session. Sign-out, sign-out-everywhere, password change and account disable publish on `SessionHub` and close the socket with 4401 within a moment; a rotated session id moves the socket to the new id. Revocations made in another process (the recovery CLI, another instance) never reach `SessionHub`, so each socket also re-checks its session every 15 seconds without counting that as session activity.

## Notifications

`state.notifier()?.notify(NewNotification::new(user_id, level, title).body(..).link("/servers/<id>"))` stores a notification and pushes it on `notifications:{user_id}`. Titles are 1 to 200 characters, bodies up to 2000, and links must be in-app paths starting with a single `/`.

| Route | Purpose |
| --- | --- |
| `GET /api/v1/notifications?unread=&limit=&before=` | Newest first; `limit` defaults to 50 and is capped at 200; pass `next_before` as `before` for the next page |
| `POST /api/v1/notifications/{id}/read` | Mark one read; another account's id is 404 |
| `POST /api/v1/notifications/read-all` | Mark all read; returns `{marked}` |

Marking read also publishes `notification_read` or `notifications_read_all` so other tabs update. The `notifications.retention` job deletes notifications older than 90 days.

## Tests

`crates/gw-server/tests/ws_browser.rs` runs a real listener on 127.0.0.1 with a tokio-tungstenite client (`tests/support/ws.rs`). `tests/notifications_api.rs` covers the REST routes with the shared authorization helper.
