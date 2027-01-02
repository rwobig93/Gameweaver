# Notifications

Audience: people who use Gameweaver

See events in the web page, get them by email, or send them to a webhook or Discord

## Read notifications

1. Select the bell in the top bar
2. Filter with **Unread only** or **Level**
3. Choose **Open** to go to the server or host, **Mark read** or **Mark all read**

**Load older** shows more. Notifications are kept for 90 days. New ones also pop up; errors stay until you close them

## Watch a server or host

Open it and choose **Watch**. Choose **Watching** to stop. Owners are always told

## Get notifications by email

1. Open **Account > Notifications**
2. Under **Email notifications**, turn on the events you want

Your address must be confirmed, and [email](email.md) must be set up

## Events

| Event | When |
| --- | --- |
| Server crashed | A server stopped without being asked, or failed to start |
| Server stalled | A server stopped answering (not sent yet) |
| Update available | A newer game, mod or Gameweaver version exists |
| Backup failed | A backup could not be made, or lacks files that [Windows deduplicated](troubleshooting.md#files-are-deduplicated-by-windows) |
| Host offline | A host has been disconnected for two minutes |
| Activity failed | A long job such as an install failed (not sent yet) |

Server and host events go to the owner and to watchers who can still see it. A crashing server is announced at most once every 10 minutes

## Send alerts to a webhook or Discord

1. Open **Admin > Notification channels** (needs `settings.manage`) for all events, or **Account > My channels** for your own servers and hosts
2. Choose **Add channel**
3. Pick the **Type**, enter a **Name** and the **URL**, and tick the **Events**
4. For a webhook, enter a **Signing secret** of 16 to 256 characters
5. Choose **Create channel**, then **Send test message**

The channel shows **Working** or **Failing**. Use its **Enabled** switch to pause it

The URL and secret are stored encrypted and never shown again. The URL must use `https` and be public. For a host on your network, add it to **Allowed private hosts**

### Set up Discord

1. In Discord, open the channel settings, **Integrations**, **Webhooks**, and create one
2. Copy the webhook URL
3. Add a channel of type **Discord webhook** and paste it

### Your own channels

You need to own a server or host. You can have up to 10. They get only events about what you own, and no update notices. Admins can see, disable and delete them

## Verify a webhook

Each request is a JSON `POST` with `id`, `event`, `level`, `title`, `body`, `url` and `created_at`

| Header | Value |
| --- | --- |
| `X-Gameweaver-Signature` | `sha256=` and the hex HMAC-SHA-256 of `<timestamp>.<body>` with your secret |
| `X-Gameweaver-Timestamp` | Unix seconds used in the signature. Reject old values |
| `X-Gameweaver-Event` | The event id |
| `X-Gameweaver-Delivery` | The same on every retry |

A timeout or a `408`, `425`, `429` or `5xx` answer is retried three times. A channel sends at most 30 messages a minute

Back to the [user guide](README.md)
