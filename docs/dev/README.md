# Developer guide

Audience: contributors and maintainers.

Start with [setup.md](setup.md): `just setup` then `just test` gives a working checkout. Every page below exists and is kept current; the layout it all follows is in [conventions.md](conventions.md).

| Topic | Page |
| --- | --- |
| Contributing and merge flow | [CONTRIBUTING.md](../../CONTRIBUTING.md) |
| Agent and repository index | [AGENTS.md](../../AGENTS.md) |
| Conventions | [conventions.md](conventions.md) |
| Architecture: components, trust boundaries, flows, crates, web feature map | [architecture.md](architecture.md), [self-update.md](self-update.md) |
| Database layer | [database.md](database.md) |
| REST API documentation and generated clients | [api.md](api.md) |
| Realtime: event bus, WebSocket, notifications | [realtime.md](realtime.md) |
| Woven <-> server wire protocol | [protocol.md](protocol.md) |
| Documentation style | [style.md](style.md) |
| Web frontend | [web.md](web.md) |
| Accessibility (WCAG 2.2 AA) checks and manual passes | [accessibility.md](accessibility.md) |
| Woven: module map, local state, connection, command executor, tests | [woven.md](woven.md) |
| Woven as a service: keys, accounts, systemd unit, self-update | [woven-service.md](woven-service.md) |
| Woven game runtime: shim, isolation, game accounts, reconciliation, console, metrics | [woven-runtime.md](woven-runtime.md) |
| Installs, config apply, mods, backups, schedules, file manager and file safety | [woven-content.md](woven-content.md) |
| Game definitions, layering, placeholders and launch rules | [game-definitions.md](game-definitions.md) |
| Server query probes (A2S, Minecraft) | [query-probes.md](query-probes.md) |
| Setup, first test run, tasks and common problems | [setup.md](setup.md) |
| CI: pipelines and jobs; runners and caches | [ci.md](ci.md), [ci-runners.md](ci-runners.md) |
| Release flow, builds and packages, dry run, keys, first release | [release.md](release.md), [release-builds.md](release-builds.md), [release-dry-run.md](release-dry-run.md), [release-keys.md](release-keys.md), [first-release-checklist.md](first-release-checklist.md) |
| Windows zip install, services and packaging | [windows-packaging.md](windows-packaging.md) |
| Linux tarball install, deb and rpm packages, units and packaging | [linux-packaging.md](linux-packaging.md) |
| Dependency policy, licences, supply-chain settings and review checklist | [dependencies.md](dependencies.md) |
| Security, threat model, residual risks and OS hardening | [security.md](security.md), [security-accounts.md](security-accounts.md), [security/threat-model.md](security/threat-model.md), [security/residual-risks.md](security/residual-risks.md), [security/hardening-report.md](security/hardening-report.md) |
| Decisions: [TLS crypto provider](adr/0001-tls-crypto-provider.md), [game process isolation](adr/0002-game-process-isolation.md), [persistent game processes](adr/0003-persistent-game-processes.md), [privileged update helper](adr/0004-privileged-update-helper.md) | [adr/](adr/) |
| Testing | [testing.md](testing.md) |
| Documentation coverage: feature to user guide and screenshot map, known gaps, the link check | [docs-coverage.md](docs-coverage.md) |
| Generated references: rustdoc (`docs:rustdoc` artifact) and the OpenAPI document | [ci.md](ci.md#rustdoc), [api.md](api.md) |

Security vulnerability reporting is described in [SECURITY.md](../../SECURITY.md).

Back to the [documentation index](../README.md).
