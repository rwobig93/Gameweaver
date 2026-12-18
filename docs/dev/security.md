# Security scanning

Scanner coverage, the gaps GitLab Free leaves, how the scheduled audit is set up, and how secrets are encrypted at rest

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
