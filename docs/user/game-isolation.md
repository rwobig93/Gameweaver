# Game isolation

Audience: people who run game hosts

Game servers are kept apart from Woven, but not from each other

## Game servers on one host share trust

All game servers on a host run under the same account and can reach each other's files:

- A hostile mod in one server can read and change every other server on that host, including yours
- It can also pose as any server when it reports to Woven
- A [public host](hosts.md#sharing-and-limits) puts other people's servers next to yours

So:

1. Install only mods and plugins you would trust with every server on the host
2. Put servers that must stay apart on separate hosts

There is no per-server isolation

## What a game cannot reach

Each game runs as the low-privilege account `gameweaver-game`. It cannot reach Woven's keys and settings, SteamCMD sign-ins or backups

| | Linux | Windows |
| --- | --- | --- |
| Can write | The servers folder only | The servers folder |
| Default limits | 80% of host memory, 4096 tasks, no CPU limit | Memory, CPU and process limits per server |

On Linux, change limits with a systemd drop-in for the unit `gw-game@<server>.service`. Do not weaken the other settings in the unit files

Woven checks its folder permissions at start and warns on the host page if something changed

## Turn isolation off

Only on a test host. A game can then read Woven's files, including the host key, and Woven warns at every start

1. Set `isolation = "none"` in the `[runtime]` section of `woven.toml`
2. On Linux, run `sudo systemctl edit gw-game@.service` and add:

```ini
[Service]
User=gameweaver-woven
Group=gameweaver-woven
```

For the design see [ADR 0002](../dev/adr/0002-game-process-isolation.md), [ADR 0003](../dev/adr/0003-persistent-game-processes.md) and the [hardening report](../dev/security/hardening-report.md)

Back to the [user guide](README.md)
