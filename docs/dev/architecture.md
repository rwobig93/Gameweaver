# Architecture

## Crates

| Crate | Responsibility |
| --- | --- |
| `gw-protocol` | Wire types shared by server, Woven and web client |
| `gw-common` | Shared helpers and the FFI-permitted Windows service module |
| `gw-gamedef` | Game definitions, profiles and effective configuration |
| `gw-query` | Game server query probes |
| `gw-update` | Update manifest parsing and signature verification |
| `gw-db` | Repository traits with SQLite (default) and PostgreSQL backends |
| `gw-server` | Server binary: HTTP API, web UI hosting, orchestration |
| `gw-woven` | Woven host service binary |
| `gw-testkit` | Shared test fixtures and helpers |

TLS uses rustls with aws-lc-rs as the only crypto provider: [ADR 0001](adr/0001-tls-crypto-provider.md).

Unsafe code is denied workspace-wide. Only `gw-woven`, `gw-shim` and `gw-common` may opt in, using `#[allow(unsafe_code)]` on dedicated FFI modules and a `// SAFETY:` comment on every `unsafe` block.

## Data flow

Placeholder: the diagram shows the intended topology and will be refined as components land. Woven opens the connection to the server, so game hosts need no inbound ports.

```mermaid
flowchart LR
    Browser[Browser] -->|HTTPS| Server[gw-server]
    Server -->|TLS, Woven-initiated| Woven[gw-woven]
    Woven --> Game[Game server processes]
    Server --> DB[(SQLite or PostgreSQL)]
```

## Trust boundaries

- Browser to server: sessions, CSRF protection and authorisation on every resource.
- Server to Woven: authenticated, encrypted channel; a rogue Woven or a rogue server must not be accepted.
- Server and Woven to the update source: updates are signed and verified before install.
- Woven to game processes: game servers and their mods are treated as untrusted code.
- CI to release artifacts: release signing and build integrity.
- Third-party downloads (SteamCMD, game files, jars from manifests): verified before use.
