# Security scanning

Scanner coverage, the gaps GitLab Free leaves, and how the scheduled audit is set up

## Coverage

| Scanner | Covers | Runs | Job | Gate |
|---|---|---|---|---|
| Semgrep SAST (GitLab template) | web TypeScript and JavaScript | MR, main and develop pushes, web runs | `semgrep-sast` | `security:gate`, High and above |
| Secret Detection (GitLab template) | all files, recent history | MR, main and develop pushes, web runs | `secret_detection` | `security:gate`, any finding |
| clippy `-D warnings` | Rust code | MR, main and develop pushes | `lint:rust` | job fails |
| cargo-deny licenses, bans, sources | Rust dependencies | MR, main and develop pushes | `lint:rust` | job fails |
| cargo-deny advisories | Rust dependencies | daily schedule | `audit:cargo-deny` | job fails |
| osv-scanner | `Cargo.lock`, `web/pnpm-lock.yaml` | daily schedule | `audit:osv` | job fails |

## Gaps on GitLab Free

- SAST on Free is the basic Semgrep scan with a downloadable JSON report. Rust is covered only by GitLab Advanced SAST, which Free does not include, so Rust has no SAST. Compensation: clippy `-D warnings`, cargo-deny, and the fuzz and property tests.
- Secret Detection on Free produces the JSON report only.
- Dependency Scanning is Ultimate only. osv-scanner and cargo-deny replace it.
- There is no merge request security widget. `security:gate` reads the JSON reports and fails the pipeline, listing rule, file and line. It never prints the matched text.

## Scheduled advisory audit

Advisories change without a commit, so `audit:cargo-deny` and `audit:osv` run only in scheduled pipelines and fail when a security update is needed.

Create the schedule in the project (CI/CD, Schedules, New schedule):

1. Description: `Daily advisory audit`
2. Interval pattern: custom `0 5 * * *`, timezone UTC
3. Target branch: `develop`
4. Activate it, and create it as the project owner so failure emails go to the owner

A manual run of the schedule (Play) executes only the `audit:*` jobs.

## Ignores

Every ignore needs a reason and an expiry date, and is reviewed when it lapses.

- `deny.toml`: `ignore = [{ id = "RUSTSEC-YYYY-NNNN", reason = "...", expiry = "YYYY-MM-DD" }]` under `[advisories]`
- `osv-scanner.toml`: a `[[IgnoredVulns]]` table with `id`, `effectiveUntil` and `reason`

An expired entry stops applying, so the finding returns and the audit fails.
