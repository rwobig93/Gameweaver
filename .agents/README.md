# .agents

Audience: developers and coding agents.

Files that help coding agents work in this repository. Start from [AGENTS.md](../AGENTS.md).

| Path | Purpose |
|---|---|
| [project-map.md](project-map.md) | Committed, always-current map of where things live. Update it whenever you add, move or repurpose a significant path. |
| `memories/` | Committed memories that are not specific to one commit or session. |

Rules for `memories/`:

- No secrets, tokens, keys or host details; this directory is committed.
- No session state or in-progress notes; those belong in `temp/`, which is never committed.
