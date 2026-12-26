# Contributing

Audience: anyone reporting a problem, and maintainers and contributors with access to the GitLab project.

If you find a bug or want a feature, [open an issue on GitHub](https://github.com/rwobig93/Gameweaver/issues/new/choose). Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

Code changes go through merge requests in the [GitLab project](https://gitlab.wobig.tech/applications/gameweaver). External merge requests are not accepted. GitHub is a mirror, and pull requests there are not merged.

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

The release version and notes are generated from the commits on `main` ([docs/dev/release.md](docs/dev/release.md#versioning-and-release-notes)). A `feat` makes a minor release and a `fix`, `perf` or `revert` a patch release; `docs`, `chore`, `ci`, `build`, `test` and `refactor` commits are not released or listed. While the major version is 0, a breaking change (`!` before the colon) also makes a minor release.

Users read the subjects, so write them for users. Each entry starts with the commit scope as words (`steam-sync` reads "Steam sync", `General` without a scope), followed by the subject (at most 72 characters) with a capital first letter and no final full stop, and a link to the commit. Each section is sorted by scope. A breaking change adds its `BREAKING CHANGE` text to the entry. Add a `Release-Note:` footer when the subject is too technical; its text is shown instead.

```text
feat(web): add free-game filter to the Steam browser

Release-Note: Steam server browser can now filter to free games
```

Add an `Upgrade-Note:` footer when the change needs action when upgrading, such as a changed default or a manual step. The text is listed under "Upgrade notes" at the top of the release notes, whatever the commit type.

```text
fix(server): bind to loopback by default

Upgrade-Note: The server now listens on 127.0.0.1 only; set http.bind to expose it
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
