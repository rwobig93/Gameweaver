# Contributing

Audience: maintainers and contributors with access to the GitLab project.

External merge requests are not accepted. If you find a bug or want a feature, open an issue. Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## Before you start

Read [AGENTS.md](AGENTS.md) and [docs/dev/conventions.md](docs/dev/conventions.md) first. They define the project structure, code conventions and where new files belong. Every merge request confirms adherence.

## Branch flow

| Branch | Purpose |
| --- | --- |
| `feature/*` (or any topic branch) | Work in progress, branched from `develop` |
| `develop` | Integration branch; merge requests target this branch |
| `main` | Releases; protected; only `develop` merges into it |

- Branch from `develop` and open the merge request into `develop`.
- Only `develop` is merged into `main`.

## Merging

The project uses fast-forward merges only. Squash is never used, so every commit that lands is the commit that was reviewed.

- Rebase your branch onto `develop` before merging; a branch that cannot fast-forward is not merged.
- Every commit in the merge request must follow the commit format below, not only the merge request title. Each commit is linted individually. See [docs/dev/ci.md](docs/dev/ci.md) for the merge request guards and how to fix a failed commit lint.

## Commit format

Commits follow [Conventional Commits](https://www.conventionalcommits.org/). The subject line must match:

```text
^(feat|fix|perf|refactor|docs|test|build|ci|chore|revert)(\([a-z0-9-]+\))?!?: .{1,72}$
```

Examples:

```text
feat(woven): report agent version on heartbeat
fix(web): keep the server list sorted after a rename
docs: describe the update check setting
refactor(auth)!: replace session cookie format
```

A `!` before the colon marks a breaking change.

### Release notes

Add a `Release-Note:` footer to a commit when its change is user-facing. The footer text is the wording shown in the changelog.

```text
feat(web): add free-game filter to the Steam browser

Release-Note: Steam server browser can now filter to free games
```

## Local hooks

Install the commit and pre-push hooks so the same checks run locally as in the pipeline:

```bash
just hooks
```

## Documentation

Every merge request updates the documentation it affects:

- `docs/user/` for end-user behavior
- `docs/dev/` for developer-facing changes
- screenshots, when the UI changed (`just screenshots`)

## Merge request checklist

The merge request description is prefilled from the Default template. Complete every item or remove it with a reason.
