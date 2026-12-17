## Summary

<!-- What changes and why -->

## Checklist

- [ ] All commits follow conventional commits (each commit is linted; ff-only, no squash)
- [ ] Follows `docs/dev/conventions.md` (code conventions and project file structure; new paths added to `.agents/project-map.md`)
- [ ] Tests added or updated
- [ ] User docs updated (`docs/user/`)
- [ ] Dev docs updated (`docs/dev/`)
- [ ] Screenshots refreshed if UI changed (`just screenshots`)
- [ ] No secrets in code, logs or fixtures
- [ ] Migration added for schema changes
- [ ] Routes or WebSocket topics added or changed ship allow, deny and 404 cases with the shared authz test helper
- [ ] New dependencies with a `build.rs` or proc-macro were reviewed (source, maintainer, what the build script does)
