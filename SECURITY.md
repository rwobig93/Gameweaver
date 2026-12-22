# Security policy

## Reporting a vulnerability

Do not open a public issue for a vulnerability.

Report it privately by opening a confidential issue in the GitLab project (tick "This issue is confidential"). Include:

- affected component (web server, Woven host service, installer) and version
- steps to reproduce or a proof of concept
- the impact you expect

You get an acknowledgement once a maintainer has triaged the report. Please allow time for a fix before any public disclosure.

## Supported versions

Only the latest minor release receives security fixes.

## What counts as a vulnerability

- authentication or authorization bypass, including OIDC and local account handling
- access to another user's servers, secrets or audit data
- remote code execution, command injection or path traversal in the web server or Woven
- weaknesses in agent-to-server transport, update delivery or release integrity
- disclosure of stored secrets or credentials

Not in scope: issues that need an already-compromised host or administrator account, missing hardening on a deployment you configured, and findings in unsupported versions.

## CI trust model

The GitLab instance has only trusted accounts and external merge requests are not accepted, so CI jobs run code from trusted members only. Fork pipelines in the parent project are disabled, job logs and artifacts are visible to project members only, and release secrets are protected, masked, hidden and scoped to the `production` environment. Branch jobs and release jobs share the same runners; this and the other accepted residual risks are listed in [docs/dev/ci.md](docs/dev/ci.md) and, for the whole system, in [docs/dev/security/residual-risks.md](docs/dev/security/residual-risks.md), next to the [threat model](docs/dev/security/threat-model.md). If external contributions are ever accepted, runner separation and protected runners are reviewed before the first external merge request is merged.
