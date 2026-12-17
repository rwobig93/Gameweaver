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

Unsafe code is denied workspace-wide. Only `gw-woven`, `gw-shim` and `gw-common` may opt in, using `#[allow(unsafe_code)]` on dedicated FFI modules and a `// SAFETY:` comment on every `unsafe` block.
