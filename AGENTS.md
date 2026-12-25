# AGENTS.md

Audience: developers and coding agents working in this repository.

Gameweaver is a self-hosted game server manager: a web UI and API (server) control game servers on one or more hosts.
Each host runs Woven (`gw-woven`), a service that installs, runs, backs up and monitors the game servers on that host.

## Read first

1. [docs/dev/conventions.md](docs/dev/conventions.md) - project guidelines and file structure; developers and coding agents follow it
2. [.agents/README.md](.agents/README.md) - how the project map and memories are kept; the map itself is [.agents/project-map.md](.agents/project-map.md)
3. [docs/dev/README.md](docs/dev/README.md) - developer quickstart and docs index

Record every new or moved path in `.agents/project-map.md` in the same change. The map is the single source for the layout; do not duplicate it here.

## Workflow

- Run `just --list` to see every development task; prefer these recipes over ad-hoc commands.
- Branch flow: feature branch -> `develop` -> `main`.
- Commits use conventional commits; every commit is linted.
- Merge fast-forward only; no squash.
- Update the docs in every merge request that changes behaviour, paths or commands.
- Run `just ci-ready` before pushing a branch or opening a merge request: a fast check of what changed against `origin/develop` (about 2 to 5 minutes warm). The pipeline is the full gate; `just ci-ready --full` (about an hour) is a one-off for hunting flaky tests or preparing a release, not a pre-push step.

## Scratch, plans and memories

- Plans, research, handoffs and scratch files live in `temp/`; it is never committed.
- `.agents/memories/` is committed and holds non-commit-specific memories only; session state goes in `temp/`.

## Security rules

- Security first: validate input at every boundary, confine paths, and deny by default.
- Never copy secrets, tokens, keys or `temp/access/` content into committed files, memories, logs or commit messages.
- Never log secrets, tokens or credentials.
- Do not put host details (addresses, hostnames, credentials) in committed files. The public project addresses (the GitLab project and its container registry, and the GitHub repository) and the security contact address are the exception; the contact address appears only in [SECURITY.md](SECURITY.md).
