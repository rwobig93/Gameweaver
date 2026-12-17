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
