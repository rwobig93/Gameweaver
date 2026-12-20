# Set up email

Audience: administrators who run Gameweaver. This page shows how to connect the server to an SMTP server, check the connection and send a test email.

Gameweaver needs email. It sends address confirmations, password resets, invitations and notifications. Which events are emailed is chosen per account, see [notifications](notifications.md). Until the SMTP settings have passed a check and a test message was delivered, invitations and registration stay off, and the web UI shows a banner to administrators. What each email does and how the account flows behave is in [accounts](accounts.md); the local administrator recovery commands never depend on email.

## Configure SMTP

Only an Admin can read or change the SMTP settings. They are runtime settings, so a change applies at once; see [configuration](configuration.md#runtime-settings).

| Setting | Default | Meaning |
| --- | --- | --- |
| `smtp.host` | empty | Host name or address of the SMTP server |
| `smtp.port` | `587` | Port of the SMTP server |
| `smtp.tls_mode` | `starttls` | `implicit`, `starttls` or `insecure_plain`; see [TLS modes](#tls-modes) |
| `smtp.username` | empty | Account name; leave empty when the server needs no sign-in |
| `smtp.password` | empty | Account password; stored encrypted, shown as `********` and never written to the audit log |
| `smtp.from_address` | empty | Address the emails come from |
| `smtp.from_name` | `Gameweaver` | Name shown as the sender |
| `smtp.timeout_secs` | `15` | Seconds the server may take to answer one step |
| `smtp.max_per_minute` | `30` | Most emails sent per minute; the rest wait in the queue |
| `smtp.ca_certificate` | empty | CA certificate (PEM) of a relay with a private or self-signed certificate; see [Relays with a private certificate](#relays-with-a-private-certificate) |
| `smtp.trust_all_certificates` | off | "Trust all certificates": the relay's certificate is not verified at all; see [Relays with a private certificate](#relays-with-a-private-certificate) |

Changing any of these settings also sends every Admin a notification, because a changed server or sender redirects account emails.

### TLS modes

| Mode | Typical port | Behaviour |
| --- | --- | --- |
| `implicit` | `465` | TLS from the first byte |
| `starttls` | `587` | The connection must upgrade with STARTTLS. If the server does not offer it, the session fails; Gameweaver never falls back to a plain connection |
| `insecure_plain` | `25` | No encryption. The password and every email cross the network in the clear. Use it only for a relay on a trusted LAN |

Gameweaver checks the server certificate against the public certificate authorities it ships with and against the host name you entered. A server with a certificate from a private authority or a self-signed certificate is refused unless you use one of the options below.

### Relays with a private certificate

For a relay whose certificate comes from a private authority or is self-signed, choose one of these. Both apply to `implicit` and `starttls` only.

- **Paste the relay's CA certificate (recommended).** Put the PEM text of the authority that issued the relay's certificate (one or more `-----BEGIN CERTIFICATE-----` blocks, up to 64 KiB and 10 certificates) into `smtp.ca_certificate`. It is trusted for SMTP only, in addition to the public authorities, and the host name is still checked. Private keys and anything other than certificates are refused when you save.
- **Trust all certificates.** Turn on `smtp.trust_all_certificates` and the relay's certificate and host name are not verified at all: any certificate is accepted. The connection is encrypted, but the relay is not authenticated, so anyone who can intercept the traffic can impersonate it and read the password and every email. Prefer the CA certificate. While it is on, the status and validate responses show `certificate_verification_off: true` and each connection logs a warning.

Changing either setting needs a fresh second factor like any other `smtp.*` setting, notifies every Admin and drops the status back to `configured`.

### Provide the settings with environment variables

A server container can take the settings from its environment, so no one has to open the settings page. See [force a setting with the environment](configuration.md#force-a-setting-with-the-environment).

```bash
GW_SETTING__SMTP__HOST=smtp.example.com
GW_SETTING__SMTP__PORT=587
GW_SETTING__SMTP__TLS_MODE=starttls
GW_SETTING__SMTP__USERNAME=<account>
GW_SETTING__SMTP__PASSWORD=<password>
GW_SETTING__SMTP__FROM_ADDRESS=gameweaver@example.com
```

Keep the password in a secrets file or your orchestrator's secret store, not in a committed compose file.

## Validate and send a test email

Settings pass through three levels. The status is derived from the current settings, so any change to a `smtp.*` setting drops it back to `configured`.

| Status | Meaning |
| --- | --- |
| `unconfigured` | No host or sender address is set |
| `configured` | Settings exist and have not passed a check since the last change |
| `validated` | The server accepted a connection and the sign-in |
| `verified` | Validated, and a test email was delivered since the last change |

Invitations and registration need `verified`.

### Validate

**Validate** checks the settings without sending an email. It runs these steps and stops at the first that fails:

| Step | What it checks |
| --- | --- |
| `config` | The values are complete and well formed |
| `dns` | The host name resolves |
| `connect` | The server accepts a connection on the port |
| `tls` | The connection is encrypted as the mode demands and the certificate is accepted |
| `auth` | The server accepts the account and password; skipped when no user name is set |

The form can check values before you save them. Leave the password empty to reuse the stored one; that works only while the host, port, TLS mode and user name are the saved ones, so the stored password is never sent to a server you typed in. A check of unsaved values does not change the status.

```bash
curl -X POST https://<server>/api/v1/admin/smtp/validate \
  -H 'Content-Type: application/json' -H 'X-GW-CSRF: 1' \
  --cookie '<session cookie>' -d '{}'
```

A failed connection says only that the connection failed, not why. This keeps the check from mapping which hosts and ports the server can reach. A refused sign-in shows the server's reply line.

### Save

**Save** stores the form without sending anything; it is available once something changed. **Send test email** also saves first.

### Send a test email

**Send test email** sends a fixed message to the address you enter, with the saved settings, and shows the server's reply. A delivered message sets the status to `verified`.

```bash
curl -X POST https://<server>/api/v1/admin/smtp/test \
  -H 'Content-Type: application/json' -H 'X-GW-CSRF: 1' \
  --cookie '<session cookie>' -d '{"to":"you@example.com"}'
```

Both actions are limited to Admins, rate limited per account (5 test emails and 10 checks per 10 minutes) and written to the [audit log](audit.md) with the target address.

## The email queue

Account flows and notifications put emails in a queue that survives restarts. A background worker sends them:

- It sends at most `smtp.max_per_minute` emails per minute.
- A failed attempt is retried after 1, 2, 4 and 8 minutes. After the fifth failed attempt, or when the server refuses the message for good (a `5xx` reply), the email is marked `failed`.
- While the settings are incomplete, emails wait in the queue without using up attempts.
- One-time links are put together when the email is sent. The token stays encrypted in the queue and is deleted once the email is sent or has failed.
- Delivered emails are removed after 14 days and failed ones after 90 days.

Administrators list the queue, including failed emails and why they failed, with `GET /api/v1/admin/smtp/outbox?status=failed`. `GET /api/v1/admin/smtp/status` shows the status and the number of emails per state.

## Troubleshooting

| Result | Likely cause |
| --- | --- |
| `config` fails | A required value is missing, or the password was left out for a changed server |
| `dns` fails | The host name is misspelled or the server's resolver cannot reach it |
| `connect` fails | Wrong port, a firewall between the server and the SMTP server, or the SMTP server is down |
| `tls` fails with STARTTLS | The server does not offer STARTTLS on this port; try implicit TLS on `465`, or check the port |
| `tls` fails with the certificate | The certificate is not from a public authority, expired, or issued for another name than `smtp.host`; for a private authority paste its CA in `smtp.ca_certificate` |
| `auth` fails | Wrong account or password, or the provider needs an app password |
| Test email is accepted but never arrives | The recipient's spam filter or the sender address is not allowed; check the provider's sending rules |
| Emails stay queued | The settings are incomplete, or the per-minute limit holds them |

Back to the [user guide](README.md).
