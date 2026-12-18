# Security scanning

Scanner coverage, the gaps GitLab Free leaves, how the scheduled audit is set up, how secrets are encrypted at rest, and how authentication and sessions work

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

## Secrets at rest

User-facing behaviour (key locations, backup, rotation) is in [docs/user/security.md](../user/security.md). This section covers the design and the contract for code that stores secrets.

### Envelope encryption

| Piece | Choice | Why |
| --- | --- | --- |
| Cipher | AES-256-GCM from `aws-lc-rs` (`RandomizedNonceKey`) | aws-lc-rs is already the only crypto provider ([ADR 0001](adr/0001-tls-crypto-provider.md)); a second AES implementation would add crates without adding safety |
| Data key (DEK) | 32 random bytes per seal | a DEK encrypts one value, so random 96-bit nonces never repeat under a key |
| DEK wrap | AES-256-GCM under the KEK, stored as `nonce \|\| ciphertext \|\| tag` | rotation rewraps DEKs without decrypting values |
| Binding | AAD = length-prefixed `table`, `row_id`, `column`; its SHA-256 is stored as `aad_hash` and also authenticates the DEK wrap | a sealed value copied to another row or column fails to open |
| Key id | first 8 bytes of a domain-separated SHA-256 of the KEK, hex | detects a wrong or rotated KEK without revealing it |

Rows live in `secrets(id, key_id, wrapped_dek, nonce, ciphertext, aad_hash, created_at)`; `secret_kek` records the active key id. Owning rows store `secrets.id`.

### Where the code lives

- `crates/gw-server/src/crypto/envelope.rs` - seal, open and rewrap of one value; no I/O
- `crates/gw-server/src/crypto/kek.rs` - key material, KEK sources and lookup order, file creation (0400 on Unix)
- `crates/gw-server/src/crypto/kek_windows.rs` - `.dpapi` KEK files through `gw_common::dpapi`
- `crates/gw-server/src/crypto/mod.rs` - `SecretStore`, start-up key checks, rotation
- `crates/gw-common/src/dpapi.rs` - the only FFI for DPAPI and the owner-only file ACL; `gw-server` stays free of `unsafe`
- `crates/gw-db/src/repo/secrets.rs` - `SecretRepo`, ciphertext storage only

### Store a secret from a feature

Take the store from `AppState::secrets()` and bind every secret to the column that references it:

```rust
let binding = SecretBinding::new("servers", &server_id, "rcon_password_secret_id");
let secret_id = store.seal(&binding, &password).await?;
let password = store.open(&secret_id, &binding).await?; // secrecy::SecretString
```

To commit the secret with its owning row, seal first with `SecretStore::seal_row`, then call `SecretStore::insert_in` and the owner's `*_in` write inside one `Db::tx`. The closure passed to `Db::tx` cannot borrow from the caller, so move clones in; `SecretStore` is cheap to clone.

Delete the secret in the same transaction that deletes or replaces the owning row.

### Start-up checks

The server refuses to start when the KEK does not wrap every stored secret, when the KEK is missing but secrets exist, or when no KEK exists and none can be written. It generates a KEK only when the database holds no secrets. `secret_kek` tracks the active key id.

### Hygiene rules

- Key material is held in `zeroize` buffers and secret values in `secrecy::SecretString`; `Debug` for every secret-bearing type prints `[redacted]`.
- Decryption failures log the secret id, table and column, never ciphertext or plaintext.
- Never log a KEK, a DEK or an opened value, and never copy the KEK into `data_dir`.

## Authentication and sessions

User-facing behaviour is in [docs/user/security.md](../user/security.md) and [docs/user/accounts.md](../user/accounts.md). This section covers the design and the contracts other features build on.

### Where the code lives

- `crates/gw-server/src/auth/mod.rs` - `AuthState` (shared per process), `AuthError`, `OpaqueToken`, timestamps
- `crates/gw-server/src/auth/password.rs` - Argon2id hashing on the blocking pool behind a semaphore, the dummy hash for unknown accounts, the password policy
- `crates/gw-server/src/auth/session.rs` - cookie policy, `Sessions`, the `CurrentSession` and `MaybeSession` extractors, `SessionHub`
- `crates/gw-server/src/auth/csrf.rs` - CSRF middleware for every state-changing `/api/` request
- `crates/gw-server/src/auth/throttle.rs` - in-memory token buckets with exponential backoff
- `crates/gw-server/src/auth/setup.rs` - setup token file and first-admin creation
- `crates/gw-server/src/auth/accounts.rs` - sign-in, password change, reset links, enable and disable
- `crates/gw-server/src/api/auth.rs` - the `/api/v1` routes
- `crates/gw-server/src/cli_admin.rs` - `gw-server admin ...` recovery commands
- `crates/gw-server/src/audit/mod.rs` - `AuditSink`, `AuditEvent` and the log and stderr sinks
- `crates/gw-db/src/repo/users.rs`, `crates/gw-db/src/repo/sessions.rs` - accounts, reset tokens, the setup claim and sessions

### Decisions

| Concern | Choice | Why |
| --- | --- | --- |
| Password hash | Argon2id v19 PHC string, default m=64 MiB, t=3, p=1; floor m=19 MiB, t=2 enforced by config validation | OWASP floor; parameters travel with the hash so a changed config rehashes at the next sign-in |
| Unknown account | Verify against a dummy hash computed with the live parameters | Sign-in timing does not reveal whether an account exists |
| Session id | 256 random bits in the cookie; only its SHA-256 is stored | A database copy cannot be replayed as cookies |
| Cookie | `__Host-gw_session`, `Secure; HttpOnly; SameSite=Lax; Path=/` when `public_url` is `https://`; `gw_session` without `Secure` on plain HTTP, flagged by `insecure_cookie` in `GET /api/v1/session` | `__Host-` blocks subdomain cookie injection; Lax keeps top-level OIDC callbacks working |
| Lifetimes | Idle 30 min, absolute 7 days, checked by string comparison of fixed-width UTC timestamps; `last_seen_at` is written at most once a minute | No per-request write storm on SQLite |
| Rotation | `rotate_in` replaces the id hash in place on password change; sign-in always creates a new session and deletes the one presented | Defeats fixation and keeps the absolute expiry |
| CSRF | `X-GW-CSRF: 1` on `POST`, `PUT`, `PATCH`, `DELETE` under `/api/`; a body must be `application/json`; `Origin`, when sent, must equal `public_url` (or the `Host` when unset); `Sec-Fetch-Site: cross-site` is refused | The custom header forces a CORS preflight the server never answers |
| Throttle | Per IP (IPv6 by /64): burst 5, one per 12 s. Per account, failures only: burst 10, one per minute. A violation blocks for the refill time doubled per repeat, capped at 15 min | Backoff instead of lockout, so an attacker cannot lock a victim out for long |
| Setup race | `setup_claim` has a singleton primary key inserted in the same transaction as the admin | Of two concurrent setups exactly one commits |
| Randomness | Tokens and salts come from the OS CSPRNG through `getrandom` | `aws_lc_rs::rand` keeps a per-thread DRBG; on Windows, aws-lc-sys 0.48.0 aborts the process (`STATUS_STACK_BUFFER_OVERRUN`) when many threads that used it exit concurrently, and the blocking pool's threads exit when idle |

### Use the session from a feature

Take `CurrentSession` as a handler argument; it returns 401 without a valid session and caches the lookup for the request:

```rust
async fn handler(State(state): State<AppState>, current: CurrentSession) -> Result<Json<Value>, ApiError> {
    // current.user, current.session, current.key
}
```

Admin-only actions check `current.user.is_admin` until central authorization replaces the flag with the Admin role.

### Revoke sessions

Anything that changes credentials or access deletes the affected rows inside its own transaction with `SessionRepo::delete_for_user_in`, then calls `Sessions::published_user_revocation` after the commit. Long-lived connections subscribe with `state.auth.hub.subscribe()` and receive `SessionRevoked::{Session, User, Rotated}`. Revocations made by the recovery CLI run in another process and only reach the database, so connections must also re-check their session periodically.

### Throttle a new route

Call `state.auth.throttle.hit_ip(Scope::..., ip)` for every attempt and `check_account`, `fail_account` and `succeed_account` around credential checks. Take the address from the `ClientIp` extractor only, never from headers.

### Accept uploads

The CSRF middleware refuses `multipart/form-data` except under the prefixes in `MULTIPART_PREFIXES` in `auth/csrf.rs`. Upload routes add their prefix there.

### Audit

Call `state.auth.audit(AuditEvent::new(action, actor)...)`. Events never carry passwords, tokens or hashes. Until the durable audit store exists, `LogAuditSink` writes them to the server log under the `gw_audit` target and the CLI writes them to standard error.

### Recovery CLI trust boundary

`gw-server admin` works on the database directly, so host access is the trust boundary: anyone with the config file, the data directory and database write access can take over any account, and with the KEK can also open every sealed secret, including second-factor secrets once they are stored. Password reset itself needs no KEK.
