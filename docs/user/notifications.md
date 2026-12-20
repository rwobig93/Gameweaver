# Notifications

Audience: people who use Gameweaver and administrators who set up alerts. This page shows where notifications appear, how to get them by email and how an administrator sends them to a webhook or Discord.

## The notification centre

The bell in the top bar shows how many notifications you have not read. Select it to open the notification centre, where you can:

- show only unread notifications or only one level (error, warning, success, information)
- open the server, host or page a notification is about
- mark one notification or all of them read
- load older notifications

A new notification also appears as a toast, and the count updates at once on every open tab. Error toasts stay until you dismiss them; the others disappear after a few seconds. If you may manage background jobs, a toast also tells you when an activity finishes or fails. Notifications older than 90 days are deleted.

## Events

| Event | When |
| --- | --- |
| Server crashed | A game server stopped without being asked to, or failed to start |
| Server stalled | A game server is running but stopped answering (not sent yet) |
| Update available | A newer version of a game, mod or Gameweaver exists |
| Backup failed | A backup could not be made |
| Host offline | A host lost its connection |
| Activity failed | A long-running activity such as an install failed (not sent yet) |

You always get these in the notification centre. Which events reach you by email is your choice, and which reach a webhook or Discord channel is the channel's owner's.

### Who is told

A server crash or a failed backup goes to the server's owner, and to everyone who **watches** the server and may still view it. A host that stays offline for two minutes goes to the host's owner, and to everyone who watches the host and may still see it; a host that reconnects sooner, or that the server disconnected on purpose, is not announced. Owners are always told and cannot opt out. Administrators are not told about every server and host: like anyone else they hear only about what they own or watch (the instance-wide channels below remain the way to oversee everything). Ownership is read when the event happens, so after a transfer the new owner is told and the previous owner only while they watch and still have access. Disabled accounts are skipped, and nobody is told twice about one event.

### Watch a server or host

Open a server or a host you can see and select **Watch** in its header; it changes to **Watching**, and selecting it again stops watching. Owners see **Owner - always notified** instead of a button. A watch is yours alone, is kept when you lose access (you hear nothing until you can see the entity again) and is removed with the server, host or your account. Update notices are not tied to a server or host and go to those who may manage updates. Each change is announced once: a server that stays crashed does not notify again, and a server that crashes repeatedly is announced at most once every 10 minutes.

## Get notifications by email

Open **Account**, then **Notifications**, and switch on the events you also want by email. Emails go to the address of your account and only once it is verified; the page warns you when it is not. Email also needs the mail server of Gameweaver to be set up and tested, see [email](email.md). Links in these emails always use the public address of the server (`http.public_url`).

## Send alerts to a webhook or Discord

An administrator with the `settings.manage` permission opens **Admin**, then **Notification channels**.

Each channel has a name, a destination, the events it receives and an on/off switch. The destination URL and the signing secret are stored encrypted and are never shown again, only the host name is.

| Setting | Meaning |
| --- | --- |
| Webhook | Gameweaver sends a JSON POST. Enter a signing secret of 16 to 256 characters (the form can generate one) |
| Discord webhook | Gameweaver sends a message with one embed and mentions switched off |

Destinations must use `https`, and the server refuses a destination on a private, loopback or reserved address. To send to a host on your own network, add it to `net.allowed_private_hosts` first (see [configuration](configuration.md#runtime-settings)); only listed hosts may then use plain `http`.

### Set up Discord

1. In Discord open the channel settings, then **Integrations**, then **Webhooks**, and create a webhook.
2. Copy the webhook URL (it starts with `https://discord.com/api/webhooks/`).
3. In Gameweaver add a channel of type **Discord webhook**, paste the URL, choose the events and save.
4. Select **Send test message**. The channel shows **Working** when Discord accepted it.

### Verify a webhook

Every request carries these headers:

| Header | Value |
| --- | --- |
| `X-Gameweaver-Signature` | `sha256=` and the hex HMAC-SHA-256 of `<timestamp>.<body>` with your secret |
| `X-Gameweaver-Timestamp` | Unix time in seconds that went into the signature; reject old values to stop replays |
| `X-Gameweaver-Event` | The event id, for example `backup_failed` |
| `X-Gameweaver-Delivery` | The delivery id, the same on every retry |

The body is JSON with `id`, `event`, `level`, `title`, `body`, `url` (a link to the server when `http.public_url` is set, otherwise `null`) and `created_at`.

### Retries and status

Deliveries wait in a queue and are sent by a background worker. A timeout, a connection failure or a reply of 408, 425, 429 or 5xx is retried up to three more times, waiting 30 seconds, 1 minute and 2 minutes. Any other error reply fails the delivery at once. Each channel is limited to 30 messages per minute; the rest wait. The channel page shows **Working** or **Failing**, the last error (never the URL), how many deliveries are queued and how many failed. Finished deliveries are kept for the status for 7 days (failed ones for 30). A queue of more than 1,000 waiting deliveries drops new events until it drains.

Creating, changing, testing and deleting a channel is written to the [audit log](audit.md).

Channels created here are instance-wide: they receive every event of their chosen types.

## Your own channels

If you own a server or a host, open **Account**, then **My channels** to add webhook or Discord channels of your own. They work like the administrator channels (same checks, same signing, same retries and rate limit) but:

- they only receive events about the servers and hosts you own, and no `update available` notices; when a server changes owner, its events move to the new owner's channels
- you can keep up to 10, and you only see and manage your own; another account's channel does not exist as far as you can tell
- you need to own a server or a host to add one; no extra permission is needed
- channel names only need to be unique among your own channels; the same name as another account's channel or an administrator's is fine, and a name you already use is refused

Administrators see every channel in **Admin**, then **Notification channels**, marked **Personal** for yours. They can disable or delete a personal channel but not change or test it.
