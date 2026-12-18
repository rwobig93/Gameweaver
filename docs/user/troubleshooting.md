# Troubleshooting

Audience: people who install and run Gameweaver

## Check a host's connection

Run `diagnose` on the host to see whether Woven is enrolled, whether the server accepts it and what the service last reported about its connection. It never prints keys or tokens, and it exits non-zero when a check fails

```bash
sudo gw-woven diagnose
```

On Windows run `gw-woven.exe diagnose` from an elevated PowerShell

The connection lines look like this on a healthy host:

```text
enrolled server                https://gw.example.test:7443
host id                        0193f1c2-...
client certificate             ok - valid until 2027-03-18 10:04:12 UTC; renewal due from 2027-02-16 11:02:32 UTC
server accepts this host       ok - TLS 1.3 to gw.example.test:7443 in 12 ms; server trusted and certificate accepted
connection                     ok - connected since 2026-12-18 10:05:01 UTC (session 1, server 0.1.0, heartbeat every 15 s)
```

The check does not open a session, so it does not disturb a running service

## Enrollment fails

| Message | Cause | Fix |
| --- | --- | --- |
| `the server's certificate authority does not match the --ca-sha256 fingerprint` | The fingerprint was mistyped, or something between the host and the server answers in its place. The token was not sent | Copy the command again from the server. If it still fails, check the address and any proxy or load balancer in between: the Woven port must reach the server directly |
| `enrollment refused: the token is wrong, used or expired...` | Tokens work once and expire, 30 minutes by default | Create a new token |
| `too many enrollment attempts from this address` | The server limits attempts per address | Wait the number of seconds shown |
| `cannot reach ...` or `connecting to ... timed out` | The host cannot reach the Woven port, 7443 by default | Open the port on the server's firewall and check `woven.public_host` in the [server configuration](configuration.md) |
| `this host is already enrolled with ...` | The host has an identity | Add `--force` to replace it, then remove the old host on the server |
| `the gameweaver-woven account does not exist...` | Linux only: the Woven package is not installed | Install the package first, so the identity files belong to the service account |
| `an enrollment token is 64 hex characters` | The token was cut short or has extra characters | Copy the whole token; in a token file, put it on one line |

## The host does not connect

Woven retries on its own with growing pauses, from 1 second up to 1 minute, so a host comes back by itself after a server restart or network outage. The `connection` line of `diagnose` and the service log show why the last attempt failed

| Message | Cause | Fix |
| --- | --- | --- |
| `this host is not enrolled; run gw-woven enroll` | No identity yet | [Enroll the host](install-woven.md#enroll-a-host); a running service connects within 10 seconds |
| `the server refused the client certificate (HTTP 401)` | The host was disabled or removed on the server, or its certificate expired | Enroll the host again with a new token and `--force` |
| `the server revoked this host` | The host was disabled or removed while connected. Woven stops connecting | Enroll the host again with a new token and `--force`, then restart the service |
| `the server requires Woven ... or later` | The server is newer than this Woven | Update Woven on the host. Until then it checks once an hour |
| `the server cannot check the host right now (HTTP 503)` | The server cannot reach its database | Fix the server; the host reconnects by itself |
| `... is not protected: ...; Woven refuses to use it` | Another account can read an identity file | Restore the permissions as shown in [install-woven](install-woven.md#how-the-host-identity-is-protected) |
| `client certificate` shows `expired` | The host was offline for longer than the certificate lasts, 90 days | Enroll the host again with a new token and `--force` |

Woven renews its certificate by itself while it can reach the server, so it only expires when the host is offline for a long time

Back to the [user guide](README.md)
