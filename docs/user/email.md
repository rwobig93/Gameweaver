# Set up email

Audience: people who run a Gameweaver server

Gameweaver sends invitations, password resets, address confirmations and notifications by email. Invitations and registration stay off until a test email has arrived

## Set up and test

1. Open **Admin > Email**
2. Under **SMTP settings**, enter **SMTP server**, **Port**, **Encryption**, **From address** and, if needed, **Username** and **Password**
3. Choose **Validate**. It shows which step fails, and sends nothing
4. Enter an address in **Send test email to** and choose **Send test email**. This also saves

**Delivery status** shows **Verified** when done. Changing a setting means testing again

Only an admin can read or change these settings, and admins are notified of each change

## Encryption

| Choice | Port | Notes |
| --- | --- | --- |
| STARTTLS | 587 | Never falls back to an unencrypted connection |
| Implicit TLS | 465 | Encrypted from the start |
| No encryption | 25 | Password and mail cross the network readable. Trusted network only |

## Private certificates

If your mail server's certificate is self-signed or from your own authority:

- Paste the CA certificate into **Relay CA certificate** (recommended)
- Or turn on **Trust all certificates**. Nobody checks who you are talking to, so anyone on the network path can read your password

## Provide the settings with environment variables

```bash
GW_SETTING__SMTP__HOST=smtp.example.com
GW_SETTING__SMTP__PORT=587
GW_SETTING__SMTP__TLS_MODE=starttls
GW_SETTING__SMTP__USERNAME=<account>
GW_SETTING__SMTP__PASSWORD=<password>
GW_SETTING__SMTP__FROM_ADDRESS=gameweaver@example.com
```

Keep the password in a secret store. See [force a setting](configuration.md#force-a-setting-with-the-environment)

**From name** is on the page too. `smtp.timeout_secs` (15) and `smtp.max_per_minute` (30) are not; see [configuration](configuration.md#runtime-settings)

## The email queue

Emails wait in a queue that survives restarts. A failed one is tried five times, then marked failed. **Messages that failed to send** on the Email page shows why

## Fix problems

| Result | Likely cause |
| --- | --- |
| `config` fails | A value is missing, or you must enter the password again after changing the server |
| `dns` fails | Misspelled host name |
| `connect` fails | Wrong port, firewall, or the mail server is down |
| `tls` fails | No STARTTLS on that port, or the certificate is untrusted, expired or for another name |
| `auth` fails | Wrong account or password, or you need an app password |
| Test is accepted but never arrives | Spam filter, or the sender address is not allowed |
| Emails stay queued | Settings are incomplete, or the per-minute limit holds them |

## API

| Call | Purpose |
| --- | --- |
| `POST /api/v1/admin/smtp/validate`, `.../test` | Check, or send a test with `{"to": "..."}` |
| `GET /api/v1/admin/smtp/status` | Status and queue counts |
| `GET /api/v1/admin/smtp/outbox?status=failed` | Failed emails |

Back to the [user guide](README.md)
