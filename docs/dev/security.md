# Security

Audience: developers and coding agents. Scanner coverage and the scheduled audit, secrets at rest, background jobs and settings, response and outbound policies, the Woven channel, catalog input and update signing.

Sign-in, sessions, second factor, API tokens, identity providers, permission checks and IP rules: [security-accounts.md](security-accounts.md).

## Threat model and residual risks

[security/threat-model.md](security/threat-model.md) maps every threat per trust boundary to its control, code and test, and lists the controls that still lack a test. [security/residual-risks.md](security/residual-risks.md) holds the open, proposed and accepted risks with the owner decisions behind them. [security/hardening-report.md](security/hardening-report.md) records the `systemd-analyze security` scores of the Linux units, what was tightened and how to verify the OS hardening by hand. Update both when a control changes.

## Coverage

| Scanner | Covers | Runs | Job | Gate |
|---|---|---|---|---|
| Semgrep SAST (GitLab template) | web TypeScript and JavaScript | MR, main and develop pushes, web runs | `semgrep-sast` | `security:gate`, High and above |
| Secret Detection (GitLab template) | all files, recent history | MR, main and develop pushes, web runs | `secret_detection` | `security:gate`, any finding |
| clippy `-D warnings` | Rust code | MR, main and develop pushes | `lint:rust` | job fails |
| cargo-deny licenses, bans, sources | Rust dependencies | MR, main and develop pushes | `lint:rust` | job fails |
| cargo-deny advisories | Rust dependencies | daily schedule, main pushes, develop pushes (warning only) | `audit:cargo-deny` | job fails; `release:publish` needs it |
| osv-scanner | `Cargo.lock`, `web/pnpm-lock.yaml` | daily schedule, main pushes, develop pushes (warning only) | `audit:osv` | job fails; `release:publish` needs it |

## Gaps on GitLab Free

- SAST on Free is the basic Semgrep scan with a downloadable JSON report. Rust is covered only by GitLab Advanced SAST, which Free does not include, so Rust has no SAST. Compensation: clippy `-D warnings`, cargo-deny, and the fuzz and property tests.
- Secret Detection on Free produces the JSON report only.
- Dependency Scanning is Ultimate only. osv-scanner and cargo-deny replace it.
- There is no merge request security widget. `security:gate` reads the JSON reports and fails the pipeline, listing rule, file and line. It never prints the matched text.

## Scheduled advisory audit

Advisories change without a commit, so `audit:cargo-deny` and `audit:osv` run on the daily schedule as well as on code changes. They run in every `main` pipeline, where `release:publish` needs both, so a release is never published while a dependency has a known advisory. On `develop` pushes they run with `allow_failure: true` (a warning that shows a new advisory before the merge to `main`); merge requests skip them. The release dry run runs them too. The daily schedule fails when a security update is needed.

Create the schedule in the project (CI/CD, Schedules, New schedule):

1. Description: `Daily advisory audit`
2. Interval pattern: custom `0 5 * * *`, timezone UTC
3. Target branch: `develop`
4. Activate it, and create it as the project owner so failure emails go to the owner

A manual run of the schedule (Play) executes only the scheduled jobs (`audit:*`, `container:rescan`).

## Ignores

Every ignore needs a reason and an expiry date, and is reviewed when it lapses.

- `deny.toml`: `ignore = [{ id = "RUSTSEC-YYYY-NNNN", reason = "...", expiry = "YYYY-MM-DD" }]` under `[advisories]`
- `osv-scanner.toml`: a `[[IgnoredVulns]]` table with `id`, `effectiveUntil` and `reason`

An expired entry stops applying, so the finding returns and the audit fails.

## Secrets at rest

User-facing behavior (key locations, backup, restore, rotation) is in [docs/user/secrets.md](../user/secrets.md). This section covers the design and the contract for code that stores secrets.

### Envelope encryption

| Piece | Choice | Why |
| --- | --- | --- |
| Cipher | AES-256-GCM from `aws-lc-rs` (`LessSafeKey`) | aws-lc-rs is already the only crypto provider ([ADR 0001](adr/0001-tls-crypto-provider.md)); a second AES implementation would add crates without adding safety |
| Randomness | keys and nonces from `getrandom` (the OS generator), never aws-lc's RNG | aws-lc zeroizes its per-thread DRBG at process exit, and on Windows a thread still drawing from it then aborts the process (`0xC0000409`); `RandomizedNonceKey` draws from that RNG, so it is not used |
| Data key (DEK) | 32 random bytes per seal | a DEK encrypts one value, so random 96-bit nonces never repeat under a key |
| DEK wrap | AES-256-GCM under the KEK with a random nonce, stored as `nonce \|\| ciphertext \|\| tag` | rotation rewraps DEKs without decrypting values; one wrap per stored secret stays far below the 2^32 random-nonce limit |
| Binding | AAD = length-prefixed `table`, `row_id`, `column`; its SHA-256 is stored as `aad_hash` and also authenticates the DEK wrap | a sealed value copied to another row or column fails to open |
| Key id | first 8 bytes of a domain-separated SHA-256 of the KEK, hex | detects a wrong or rotated KEK without revealing it |
| KEK file | 64 hex characters on every OS; mode 0400 on Unix, protected DACL for `SYSTEM`, `Administrators` and the owner on Windows | a backed-up KEK restores on new hardware; the file permissions keep other local users out |

Rows live in `secrets(id, key_id, wrapped_dek, nonce, ciphertext, aad_hash, created_at)`; `secret_kek` records the active key id. Owning rows store `secrets.id`.

### aws-lc randomness on Windows

rustls handshakes and the self-signed certificate (rcgen) still draw from aws-lc's random generator. On Windows, aws-lc-sys 0.48.0 aborts the process (`0xC0000409`) in two known ways: a thread draws after the exit-time zeroization has begun (related upstream issue [aws/aws-lc#3818](https://github.com/aws/aws-lc/issues/3818)), or the process's first draw runs while the CPU jitter entropy source fails its start-up checks (`tree_jitter_initialize_once`), which the library tests hit in about 1 run in 10 under parallel load. Mitigations: `main` shuts the tokio runtime down and joins its threads before returning, certificate generation runs on one thread that lives until the process exits, nothing on the blocking pool draws from aws-lc, and the certificate test runs in `tests/it/tls.rs`, away from the CPU-heavy library tests. The jitter abort can still hit the first handshake or the first certificate on a busy host; building aws-lc-sys with `AWS_LC_SYS_NO_JITTER_ENTROPY=1` removes it, seeding from the operating system generator instead. Builds set `AWS_LC_SYS_NO_JITTER_ENTROPY=1` in `.cargo/config.toml`, so aws-lc is compiled without CPU jitter entropy and seeds its DRBG from the OS generator; any build that bypasses the repository's cargo config (for example a container build from another directory) must set the same variable.

### Where the code lives

- `crates/gw-server/src/crypto/aead.rs` - AES-256-GCM key with `getrandom` nonces, and the random source for key material
- `crates/gw-server/src/crypto/envelope.rs` - seal, open and rewrap of one value; no I/O
- `crates/gw-server/src/crypto/kek.rs` - key material, KEK sources and lookup order, file creation (0400 on Unix, owner-only DACL on Windows)
- `crates/gw-server/src/crypto/mod.rs` - `SecretStore`, start-up key checks, rotation
- `crates/gw-common/src/acl.rs` - the only FFI for the owner-only file ACL; `gw-server` stays free of `unsafe`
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
- Draw key material and nonces with `getrandom`, not `aws_lc_rs::rand` or `RandomizedNonceKey`.

## Background jobs

- There is no unauthenticated job dashboard: every route below `/api/v1/jobs` requires the global `jobs.manage` verb. The one exception is reading: holders of `game.manage` also see the runs and logs of the jobs that keep the game catalog (`Job::audience`), over the API and live.
- Manual starts (`job.run`, including refused ones), cancellations (`job.cancel`) and setting changes (`job.update`) are audited with the actor and client address.
- Each job runs at most once at a time per process and, through a `job_locks` lease, across server instances. What that guarantees, and what it cannot, is at the top of `jobs/lease.rs`.
- Run history is pruned after 30 days by the `jobs.prune` job.
- Run messages and log lines are single-line, capped at 500 bytes and pass `jobs/filter.rs` before they are stored or sent: credentials, tokens, IP addresses, file paths, email addresses and the query of a link are replaced, and a text the filter cannot judge is withheld. The filter is the last line of defense; jobs still must not put secrets in errors.

## Runtime settings

- Sensitive settings are sealed through `SecretStore` and never appear in API responses (shown as `********`) or in audit changes.
- PATCH enforces `admin_only` and a per-key required verb (`updates.*` also needs `system.update`); a request with any refused key writes nothing.
- Settings forced by `GW_SETTING__` environment variables are read-only through the API (409 `setting_forced`), and an unknown or invalid override stops the server at start. An override of a setting that an earlier release had (`RETIRED` in `settings/mod.rs`) is ignored with a warning.
- Changes to `auth.*` and `net.*` settings notify the Admins; settings events carry keys only, never values.
- Every changed key is audited as `setting.update`, and `setting.*` events are security events that survive audit queue pressure.

## Content-Security-Policy

- Every response carries `default-src 'none'` with `script-src 'self'` and `style-src 'self'`; the policy is built in `crates/gw-server/src/http/headers.rs`.
- `style-src-elem 'self' 'unsafe-inline'` allows the inline `<style>` elements that Radix (react-remove-scroll-bar, Select viewport) and xterm.js inject; `style-src-attr 'none'` keeps inline `style` attributes blocked. Scripts never get `unsafe-inline`.
- Injected `<style>` rules cannot load anything from another host because `img-src` is `'self' data:`, `font-src` is `'self'`, `manifest-src 'self'` serves the web app manifest and everything else falls to `default-src 'none'`.
- No setting adds a host to the policy. Game images from Steam or an admin's link are fetched by the server, which serves its own copy ([game images](#game-images)).
- `web/e2e/csp-smoke.spec.ts` fails on any violation from these components under the exact policy.

## API document

`/api/openapi.json` requires a session unless `api.public_spec` is true. The document lists routes and field names, with no examples or secrets.

## Outbound email

- The SMTP password is a sealed runtime setting (`smtp.password`): masked in the API and redacted in the audit trail.
- Validate and test make the server connect to a host an Admin names. They require `settings.manage` plus the Admin role, are rate limited per account (test 5 and validate 10 per 10 minutes) and are audited. Connection failures return one fixed message with no refused, filtered or timeout distinction; sign-in and send failures show only the server's reply line. Private hosts are allowed so LAN relays work.
- The stored password is reused for an unsaved check only while the host, port, TLS mode and username match the saved ones.
- TLS: `starttls` is required with no downgrade, `implicit` is TLS from the first byte, and `insecure_plain` must be chosen explicitly. Certificates are verified against bundled public roots and the host name, with `aws-lc-rs` only.
- One-time tokens are sealed in the outbox, rendered at send time and deleted once the message is sent or has failed. Message bodies are never logged, template variables are escaped, links are built only from `http.public_url`, and control characters are stripped from subjects.
- A change to any `smtp.*` setting needs fresh MFA (the `secrets` step-up group) and notifies every Admin.
- Certificates are verified against the bundled public roots plus the optional Admin-only `smtp.ca_certificate` (PEM `CERTIFICATE` blocks only; keys and other items are refused on save; at most 64 KiB and 10 certificates; trusted for SMTP only). `smtp.trust_all_certificates` skips certificate and host name verification for `implicit` and `starttls`, so the relay is not authenticated; handshake signatures are still verified with `aws-lc-rs`. It logs a warning on every connection setup and is reported as `certificate_verification_off` by the SMTP status and validate endpoints. Changing either setting is an `smtp.*` change: fresh MFA (`secrets` step-up), Admin notification and a status reset, and both are part of the status digest.

## Outbound HTTP (SSRF policy)

Every server-side fetch made for a user goes through `gw_common::net::NetClient`. URLs must be `https` (`http` only for allowlisted hosts) without userinfo, and may be limited to caller hosts. Addresses are filtered at connect time inside the `reqwest::dns::Resolve` resolver, which returns only vetted addresses, so DNS rebinding cannot swap in a second answer; IP-literal URLs skip DNS and get the same rules from the URL check. Loopback, RFC 1918, CGNAT, unique-local and site-local addresses are private and allowed only through `net.allowed_private_hosts`; unspecified, link-local (including cloud metadata), documentation, benchmark, multicast, reserved and non-global IPv6 ranges are always refused, and IPv4-mapped, IPv4-compatible, NAT64 and 6to4 addresses are judged by the embedded IPv4 address. Allowlist name entries cover resolution and allow `http`; address and CIDR entries cover IP-literal URLs only. Redirects follow at most 3 hops, each re-checked; identity-provider requests (discovery, key set, token, profile) follow none, so a 3xx can never make the server resend a client secret or code, and discovery endpoints go through the same URL check. `64:ff9b:1::/48` (local-use NAT64) is always refused. System proxy variables are ignored; with an explicit proxy the filter sees only the proxy address. Timeouts are 10 seconds, bodies are capped per request, and TLS is rustls with the `aws-lc-rs` provider and the platform verifier.

Notification channels (`notifications/channels.rs`, `delivery.rs`, `webhook.rs`) use the same client: an Admin with `settings.manage` supplies the URL, so it is checked when saved (`check_destination`, plus the Discord host and path shape) and again by `NetClient` on every request, with no redirects (a 3xx is a failed delivery). The URL and the webhook signing secret are one sealed secret bound to the channel row; the API never returns them and the audit log records only that a field changed. Failure text on a channel is one of a fixed set of messages (blocked, timeout, connect, HTTP status) and never carries the URL, headers or reply body. A webhook is signed with HMAC-SHA-256 over `<timestamp>.<body>`; receivers should reject old timestamps. Email notifications go only to the address of the subscribed account once verified, and links use `http.public_url`, never the request host.

### Game images

`catalog/images/` fetches the images of games: the defaults from Steam, and the links that holders of `game.manage` set. They can also upload a file (`api/game_images.rs`).

- Every hop must be `https` without credentials or a port on an allowed host: Steam's image hosts for the defaults, `ui.allowed_image_hosts` for links. The guarded client follows no redirects by itself; `fetch.rs` follows at most 3 and applies the same rule to each
- `net.allowed_private_hosts` applies to links only; the requests for the defaults never reach a private address
- The same job reads the texts of games that follow a catalog from `store.steampowered.com`, with the client of the Steam sync. They are converted to plain text and cut to a length before they are stored (`catalog/steam/client.rs`)
- File names in Steam's answer are checked to stay below the folder of that app before they become an address
- A download or an upload is limited to 8 MiB, 8192 pixels per side and 16 megapixels. The format is decided by the content (PNG, JPEG or WebP), never by a name or a declared type, and the size is checked before any pixel is decoded (`media.rs`, shared with avatars). Of an animated file only the first picture is kept
- Every picture is encoded again as a JPEG, so metadata and trailing data are gone. The original bytes are never stored or served
- Files are named by the SHA-256 of their content below `game-images` in the data directory; a name from the database is checked to be a hash before it becomes a path
- All downloaded copies together take at most 512 MiB. Uploads are data and not cache: they are kept in the database (`game_image_uploads`), no job refreshes or removes them, they do not count against that limit, and their bound is one image of at most 4 MiB per game and kind
- `GET` needs `game.view`, like the game itself, and answers with a fixed content type and `nosniff`. `PUT` and `DELETE` need `game.manage` and pass the same CSRF checks as every other change; the upload route is on the multipart list in `auth/csrf.rs`
- The body of an upload is read after the permission check and counted while it is read (`api/upload.rs`, shared with avatars). The file name is never stored or logged
- An upload and a link never apply together: setting one removes the other in the same transaction, and `GameRepo::update_in` drops a link that meets an upload

## Woven PKI

User-facing steps are in [docs/user/install-woven.md](../user/install-woven.md). The server runs a private certificate authority that only Woven hosts and the Woven listener trust.

### Where the code lives

- `crates/gw-server/src/woven/ca.rs` - CA creation and loading, CSR validation, client and listener certificate issuance, `renewal_due`
- `crates/gw-server/src/woven/hosts.rs` - enrollment tokens, `authenticate_peer`, disable and delete with revocation, the token cleanup job
- `crates/gw-server/src/woven/enroll.rs` - the unauthenticated `/woven/v1/enroll` and peer-authenticated `/woven/v1/renew` routes, mounted on the Woven listener, not on `/api`
- `crates/gw-server/src/api/hosts_enroll.rs` - token creation, disable and delete under `/api/v1/hosts`
- `crates/gw-db/src/repo/{hosts,enroll_tokens,woven_certs}.rs` - `hosts`, `enroll_tokens`, `woven_ca` and `woven_certs`

### Decisions

| Concern | Choice | Why |
| --- | --- | --- |
| CA | ECDSA P-256, 10 years, path length 0, created on first start. The PKCS#8 key is sealed through `SecretStore` (binding `woven_ca`/`<id>`/`key`); it is opened only to sign and zeroized after use | The key never rests in plaintext and a database copy alone cannot sign |
| Fingerprint | Lowercase hex SHA-256 of the CA's SubjectPublicKeyInfo DER, 64 characters (`--ca-sha256`) | Survives re-issuing the CA certificate with the same key; checked against the stored value on every load |
| Tokens | 256-bit OS-random, shown once, stored only as SHA-256; 1 to 1440 minutes (default 30); at most 20 unused per account; consumed by a single conditional `UPDATE`, so two racing requests cannot both succeed | No plaintext at rest and no double use |
| Refusals | Wrong, used, expired and malformed tokens, and a disabled token creator, all get the same 401 `enrollment refused`; the attempt is audited as anonymous and denied | No oracle on token state |
| CSR | At most 8 KiB PEM; the key itself must be P-256 (uncompressed point, ECDSA-SHA256 signature) or Ed25519, whatever the signature algorithm claims; the signature must verify; the only requested extensions allowed are non-CA basic constraints, key usage and an EKU of client authentication alone. Requested names, other extensions and any CA request are refused | Only the public key is taken from the CSR; everything else in the certificate comes from the server |
| Client certificate | CN = host id, no SAN, 90 days starting 5 minutes back for clock skew, `clientAuth` only, key usage `digitalSignature`, random positive 128-bit serial recorded in `woven_certs` | One identity per host; serials let revocation work without a CRL |
| Listener certificate | Signed by the CA with a fresh key, SANs from `woven.public_host` (else the host of `http.public_url`) plus loopback, `serverAuth` only, one year, held in memory and reissued per process and at two thirds of its lifetime | A changed public host takes effect at the next start without a stored key |
| Peer check | After the TLS handshake the listener calls `authenticate_peer`: the serial must exist, belong to the host in the CN, be unrevoked and unexpired, and the host must exist and be enabled | A disabled or deleted host is refused at its next connection even though its certificate still chains |
| Renewal | `/woven/v1/renew` needs an authenticated peer and is allowed once two thirds of the current certificate's lifetime has passed (409 `renewal_not_due` before). The host's enabled state is re-checked in the issuing transaction. The previous certificate stays valid until it expires | A host cannot mint certificates at will; an in-flight renewal cannot outlive a disable |
| Revocation | Disable and delete set `revoked_at` on every certificate of the host in the same transaction, then announce the host id on `WovenState::subscribe_revocations`, which the session hub uses to close the live session | Immediate cut-off without CRLs or OCSP |
| Abuse limits | Enroll bodies are capped at 16 KiB; each client address gets 20 enroll attempts a minute, counted before the body is parsed. The address is the TCP peer; forwarded headers are ignored on the Woven listener | Bounded work for an unauthenticated endpoint |
| Step-up | Token creation and host deletion call `require_fresh_mfa(.., OperationGroup::Hosts)`; disabling is protective and does not | A stolen session cannot add or silently remove hosts |
| Logging | Tokens and CSR bodies never reach logs, audit summaries or error bodies; the request types redact them in `Debug` | `tests/it/hosts_enroll_logs.rs` checks this |

### Rotate the CA

The schema supports several trusted CAs at once: `woven_ca` rows that are not retired form the bundle returned as `ca_bundle_pem`, and exactly one is `active` (signs new certificates). There is no rotation command yet; the procedure is:

1. Insert a new CA row, not active, with its sealed key. Restart the server: the bundle now carries both CAs, and every enrollment and renewal hands hosts the two-CA bundle
2. Wait until every host has renewed at least once (at most 60 days with the 90-day lifetime), so every host trusts the new CA
3. In one transaction, clear `active` on the old CA and then set it on the new one (a unique index allows one active row), then restart. New client certificates and the listener certificate are signed by the new CA; old client certificates still chain to the old CA, which is still trusted
4. Wait until every certificate signed by the old CA has expired or been renewed (at most 90 days), then set `retired_at` on the old row and restart. Hosts drop it from their bundle at their next renewal

Woven pins the fingerprint only at enrollment; after that it trusts the bundle it was given, so the overlap is what keeps hosts connected. A compromised CA key cannot use this slow path: disable every host, retire the CA, start with a new CA and re-enroll the hosts with new tokens.

## Woven listener

The listener on `woven.bind` (`crates/gw-server/src/woven/listener.rs`) carries enrollment, renewal and the session WebSocket. The session protocol is in [protocol.md](protocol.md#sessions).

| Concern | Choice | Why |
| --- | --- | --- |
| TLS | TLS 1.3 only, ALPN `http/1.1`, aws-lc-rs; no plain HTTP or TLS 1.2 on the port | No downgrade path on the host channel |
| Client certificates | `WebPkiClientVerifier` over the CA bundle with `allow_unauthenticated()`: offered and verified, not required at TLS level | Enrollment must work before a host has a certificate |
| Route enforcement | A middleware runs `authenticate_peer` on every request that presented a certificate and attaches `WovenPeer`; `/woven/v1/ws` answers 401 without it, 503 when the check cannot run, and upgrades only to send `reject` `revoked` to a disabled or revoked host of this CA | Admission is checked per request against `hosts.enabled` and `woven_certs.revoked_at`, not just per handshake or resumed session |
| Revocation | The hub closes the live session when a host id is announced on `subscribe_revocations`, re-checks every session after a lagged announcement, every 5 minutes, and once right after a session registers | A disable takes effect immediately, and a revocation that races a connect is not missed |
| Listener certificate | Resolved per handshake from `WovenState::cached_server_identity`; an hourly task calls `server_identity()` to reissue it at two thirds of its life | Rotation without a restart |
| Connection limits | 256 pending handshakes, 10-second handshake timeout, 4096 established connections, 120 seconds without inbound bytes closes a connection, 30-second request timeout, 16 KiB bodies | Bounded work for unauthenticated peers |
| Diagnostics | An expired or not yet valid certificate is attributed to its host only after its chain verifies at a time inside its validity; other handshake failures are kept by peer address (last 64) | A forged certificate cannot write diagnostics for a host it names |
| Logging | Frame contents, certificates and keys are never logged; malformed frames are counted, not echoed | Frames can carry console output, file data and config secrets |
| Forwarded addresses | Ignored; the TCP peer is the client address | A forwarded header on this port could only be spoofed. With proxy passthrough every host shares the proxy's enrollment rate bucket |

### Woven channel tests

The trust model above is pinned by negative tests; a failing one blocks the merge. `crates/gw-server/tests/it/woven_security.rs` drives the real listener with the fake Woven from `crates/gw-testkit/src/fake_woven.rs` (forged certificates come from `crates/gw-testkit/src/pki.rs`) and lists in its module doc the cases proven elsewhere.

| Protection | Test |
| --- | --- |
| Used, expired, wrong and malformed tokens get one 401 body | `hosts_enroll.rs` `used_expired_wrong_and_malformed_tokens_get_the_same_401` |
| Refusals take the same time whatever the token state | `woven_security.rs` `refused_tokens_cost_the_same_time` |
| 20 enroll attempts a minute per address; forwarded headers do not reset it | `hosts_enroll.rs` `enrollment_is_throttled_per_address_and_bodies_are_capped`, `woven_security.rs` `forwarded_headers_do_not_reset_the_enrollment_limit` |
| A client certificate of another CA, or a self-signed copy of a host's certificate, fails the TLS handshake | `woven_listener.rs` `a_certificate_from_another_ca_is_refused`, `woven_security.rs` `a_self_signed_copy_of_a_host_certificate_is_refused_at_tls` |
| Disabled, revoked and deleted hosts are refused on reconnect; a disable ends the live session within a second | `woven_listener.rs` `disabled_and_revoked_hosts_get_reject_revoked`, `woven_security.rs` `disabling_a_host_ends_its_session_within_a_second_and_bars_reconnects` |
| Answers and server states for another host's work are dropped and audited | `woven_security.rs` `a_host_cannot_answer_for_or_report_on_another_hosts_work`, `woven_commands.rs` `answers_from_another_host_are_dropped_and_audited` |
| Oversized and binary frames, and more than 16 unknown or server-only frames, end only the sending session | `woven_security.rs` `bad_frames_end_only_the_sending_session` |
| A flood above the inbound rate disconnects only the flooding host | `woven_security.rs` `a_flood_disconnects_only_the_flooding_host` |
| An old protocol or release gets `update_required`, whatever release it claims | `woven_listener.rs` `a_protocol_mismatch_gets_update_required`, `woven_security.rs` `a_spoofed_release_does_not_pass_an_old_protocol` |
| Woven refuses a listener certificate that does not chain to the pinned CA or the stored bundle | `crates/gw-woven/tests/it/server_trust.rs` |

## Lifecycle security tests

The game life cycle (console and RCON, files, backups, SteamCMD, mods, schedules, the detached runtime) is pinned by tests that fail when a guard is removed. Per-route allow, deny and 404 rows live with each feature; the files below add the cross-feature and OS-level cases.

### Static guards

`crates/gw-woven/tests/it/static_guards.rs` scans the production code of `gw-woven` and `gw-shim` (comment lines, test files and everything after an inline `#[cfg(test)] mod` are skipped, so code placed after one is not scanned). Each guard lists the files that may use the construct with a reason; a new file fails the guard, and an entry without a match fails too. Add an entry only with a justification.

| Guard | Rule |
| --- | --- |
| Ambient filesystem | `std::fs` and `tokio::fs` only in the listed files; server directories go through `gw_common::paths::Confined` |
| Process creation | `Command::new` only in the listed launchers (isolation, `steamcmd/relay.rs`, `service/systemd.rs`, `metrics_server.rs`, `install/requirements.rs`); `gw-shim` only in `supervisor.rs` |
| No shell | no `"sh"`, `"/bin/sh"`, `"/bin/bash"`, `"bash -c"`, `"cmd /c"`, `.arg("-c")` or `.arg("/c")` |
| Secrets in formats | `Sensitive::expose()` never inside a log, `format!` or `write!` statement (the SteamCMD runscript line is the one listed exception); both `Sensitive` types print a fixed text |

### Tests

| Protection | Test |
| --- | --- |
| Hostile peers on the runtime IPC (malformed, truncated, misordered and Woven-only frames, a claimed launch of another server) close only their connection; a squatter never gets a proof | `crates/gw-woven/tests/it/lifecycle_security_ipc.rs` |
| Wrong pid, unit, creation time, MAC, unknown launch and an oversized frame | `crates/gw-woven/src/runtime/ipc_server.rs` tests |
| A runtime record whose process changed identity is never signaled | `runtime/native/tests.rs`, `runtime/native/step_tests.rs` |
| Hard-linked and foreign-owned files are refused by the file manager, log reads and backup creation (Linux and Windows) | `crates/gw-woven/tests/it/lifecycle_security_files.rs` |
| The game user cannot reach Woven state or SteamCMD files; SteamCMD never runs as the game user; polkit allows only `gw-game@<uuid>.service` and `-s1` to `-s3` | `crates/gw-woven/tests/it/lifecycle_security_packaging.rs` |
| Secrets in commands never reach `Debug` output | `crates/gw-woven/tests/it/lifecycle_security_secrets.rs` |
| A stranger reaches no console, RCON, file or backup route and queues nothing on the host; a revoked grant closes the console subscription and voids that account's transfer tokens; a deleted server voids its tokens; the password API never returns a value | `crates/gw-server/tests/it/lifecycle_security_access.rs` |
| Backup restore needs `server.backup` on source and target; orphans belong to their recorded owner and Admins | `crates/gw-server/tests/it/backups_api.rs` |
| A Steam account of another user is refused (422) and a dispatch after an ownership transfer fails with `steam_account_forbidden` without opening the password | `crates/gw-server/tests/it/steam_accounts_api.rs` |
| Passwords stay out of argv, environment and logs of SteamCMD; configuration passwords stay out of responses, stored commands and the log | `steamcmd/runner/tests.rs`, `crates/gw-server/tests/it/servers_config.rs` |
| Hostile paths and executables in definitions | `crates/gw-gamedef/tests/it/hostile_definitions.rs`, `launch.rs` tests |
| DNS rebinding and redirects to private addresses or unlisted hosts | `crates/gw-common/src/net/tests.rs`, `crates/gw-woven/src/install/tests.rs`, `catalog_security.rs` |

The Windows named-pipe, hard-link and ownership cases run in `test:rust-windows` with the rest of these binaries.

### Isolation user (manual check)

Running a game or SteamCMD as the isolation user needs root and systemd, so no automated test does it in the default run (`crates/gw-shim/tests/it/systemd.rs` is root-only and covers the unit mechanics). After a change to the units or the isolation code, run them on a Linux host as root and check that the game process runs as `gameweaver-game`, cannot read `backups_root`, `/var/lib/gameweaver-woven`, the SteamCMD runscript directory or sentry files, and SteamCMD runs as `gameweaver-steam` with its per-account home.

## Catalog untrusted input

The catalog reads input from Steam and its SteamCMD mirror, version-check hosts, an optional upstream catalog, uploads, imported bundles and original exports. Definitions, overlays and placeholders are covered in [game-definitions.md](game-definitions.md); this section lists what is validated and which tests pin it.

| Input | Control | Test |
| --- | --- | --- |
| Paths in definitions, overlays and legacy exports | `gw_common::paths::validate_relative`: relative only, no `..`, drive, UNC, `:` (ADS), device names, trailing dots or spaces, control, format (bidi, zero width) and line separator characters, lookalikes of `.` `/` `\` `:`, 1024 bytes and 64 components; also applied to the Linux path when only Windows is used | `hostile_definitions.rs` `hostile_paths_are_refused_in_every_definition_field`, `catalog_security.rs` `a_hostile_original_export_converts_without_unsafe_paths_or_leaks` |
| Launch interpreters, JVM options, environment | Interpreter enum allowlist, explicit JVM option allowlist (everything else, including `-XX:Flags` and `-D` class loader properties, is refused), `dotnet` with version options only and an allowlist of .NET settings ([rules](game-definitions.md#net-rules)), denied environment names, every overlay patch that chooses a program, arguments, environment, path, stop command or backup content admin-only on each route that stores a profile, gives it to a server or takes it away; so is removing a resource the backup settings name | `hostile_definitions.rs` `only_allowlisted_interpreters_parse`, `jvm_options_outside_the_allowlist_are_refused`, `raw_args_need_an_admin_in_definitions_and_overlays`, `profile_layers_api.rs` `each_admin_patch_needs_an_admin_on_every_route`, `giving_and_taking_a_shared_profile_are_checked_and_keeping_it_is_not`, `host_profile_api.rs` `an_editor_cannot_take_a_resource_out_of_the_backups` |
| Placeholder values | Per-context escaping or rejection (INI, JSON, XML, raw, argv, batch, env); secrets masked in `Debug` and absent from errors | `hostile_definitions.rs` placeholder tests |
| Version-check and upstream fetches | `gw_common::net::NetClient` for every request: https only, connect-time address vetting, 3 redirects each re-checked, per-game `allowed_download_hosts`, 5 MiB response cap, query strings never in errors | `catalog_security.rs` `version_check_*`, `redirects_to_internal_targets_are_refused`, `dns_rebinding_gets_no_second_chance`, `the_upstream_refuses_internal_urls` |
| Steam sync | The games come from the signed game catalog, else from the list compiled into the server; answers of `api.steamcmd.net` and `store.steampowered.com` are size-capped, matched to the requested app and cleaned, and cannot change which server belongs to which game | `catalog/steam/servers.rs` unit tests, `steam_catalog.rs`, `catalog_security.rs` `steam_responses_are_size_capped_and_redirects_to_internal_hosts_refused` |
| Game catalog | The signature of `index.json` is checked before anything else of the archive is used, only with the two embedded catalog keys or the key of the custom source; release keys sign no catalog and catalog keys no release. Every file must match the index, in both directions. Links, special files, unsafe paths and duplicates are refused. Limits: 16 MiB packed, 64 MiB unpacked, 20,000 entries, 4 MiB per file, depth 8, ratio 100, 1 MiB per entry, 60 s per request. Public addresses may not redirect, a custom one only on the same host; private hosts need `net.allowed_private_hosts` | `catalog_sync.rs`, unit tests in `catalog/repo_sync/` |
| Game catalog replay | The highest publish is stored per source and key, and a lower one is ignored. Once the next key was accepted, the current one is retired. The copy on disk is checked again on every read | `catalog_sync.rs`, `catalog_repo.rs` |
| Bundles and portable documents | Size cap after decompression, strict parsing with unknown fields refused, per-game validation, `extra_args` stripped without `settings.manage`, one transaction | `catalog_security.rs` `bundle_bombs_are_cut_off_at_the_cap`, `hostile_games_in_a_bundle_are_rejected_one_by_one` |
| Uploads | Server-generated UUID paths, file name kept as cleaned metadata, cap enforced while streaming, one current file | `catalog_security.rs` `upload_filenames_are_metadata_and_never_paths`, `concurrent_set_current_calls_never_leave_two_current_files` |
| Authorization and CSRF | Every catalog write is `game.manage` (profiles `profile.edit` or a grant); form content types and cross-site requests are refused; multipart only on the upload routes | `catalog_security.rs` `catalog_routes_*`, `catalog_writes_refuse_cross_site_form_posts`, `woven_downloads_are_denied_to_unrelated_hosts_and_games` |

### Fixed findings

Every finding of the review has a regression test; none is open. The suffix list for S4-7 is a small built-in list, not the full public suffix list.

| Id | Severity | Fix | Test |
| --- | --- | --- | --- |
| S4-1 | low | `validate_relative` refuses lookalikes of `.`, `/`, `\` and `:` (a targeted denylist, `gw_common::text::is_path_lookalike`; other non-ASCII names stay valid because game files use them) | `hostile_definitions.rs` `unicode_lookalike_paths_are_refused` |
| S4-2 | low | `validate_relative` refuses bidi, zero width and other Cf format characters and U+2028, U+2029 (`gw_common::text`) | `hostile_definitions.rs` `format_characters_in_paths_are_refused` |
| S4-3 | medium | JVM options are an explicit allowlist (memory, GC selection and tuning, encoding, module options); `-XX:Flags`, `-XX:VMOptionsFile`, `-XX:+Unlock...`, `-D` class loader, policy and library properties and every other option are refused | `hostile_definitions.rs` `dangerous_jvm_xx_and_property_options_are_refused` |
| S4-4 | low | denied environment names cover the loader, locale, allocator, interpreter and shell variables, the `BASH_FUNC_` and `_JAVA_` prefixes and `SYSTEMROOT`, `WINDIR`, `PROMPT`; `LD_LIBRARY_PATH` stays allowed on purpose | `hostile_definitions.rs` `loader_injection_environment_names_are_refused` |
| S4-5 | low | readiness regexes are compiled with a 1 MiB size limit, so repetition bombs are refused | `hostile_definitions.rs` `regex_repetition_bombs_are_refused` |
| S4-6 | low | INI, raw, argument and environment contexts reject U+0085, U+2028, U+2029 and Cf format characters in values and literals | `hostile_definitions.rs` `unicode_line_separators_are_rejected_in_line_contexts` |
| S4-7 | medium | `allowed_download_hosts` wildcards need two labels after `*.` and may not cover a known multi-label public suffix (`*.co.uk`, `*.github.io`) | `catalog_security.rs` `download_host_wildcards_over_public_suffixes_are_refused` |
| S4-8 | low | `csv_cell` neutralizes a formula after leading blanks and format characters | `catalog_security.rs` `csv_cells_with_leading_blanks_cannot_start_a_formula` |
| S4-9 | low | upload file names lose Cf format characters | `catalog_security.rs` `upload_filenames_lose_bidi_and_format_characters` |

## Update signing

Every update is verified on the device that installs it, by the component (server or Woven) and again by the privileged update helper. The panel only relays signed manifests and artifacts, so a compromised panel cannot push unsigned code. Key custody, rotation and the compromise playbook are in [release-keys.md](release-keys.md); the release flow is in [release.md](release.md#release-keys).

### Where the code lives

| Path | Role |
| --- | --- |
| `crates/gw-update/src/manifest.rs` | Manifest schema, scopes and kind-aware artifact keys |
| `crates/gw-update/src/keys.rs` | Embedded release keys (current and next), key IDs, `keys.json` statements |
| `crates/gw-update/src/verify.rs` | Signature, scope, replay, version, major-jump and floor checks |
| `crates/gw-update/src/trust.rs` | Anti-rollback trust state and `rollback_allowed` |
| `crates/gw-update/src/download.rs` | Size- and hash-checked staging |
| `crates/gw-update/src/swap.rs` | Binary swap and rollback, called only by the helper |
| `crates/gw-update/src/records.rs` | Update request, health and restore reports, helper state and published status |
| `crates/gw-update-helper/` | Privileged helper: spool rules, apply, health wait, rollback and recover, and `seed-package`, which verifies an installed package against a signed `SHA256SUMS` or bundle manifest before caching it as the rollback source ([ADR 0004](adr/0004-privileged-update-helper.md)) |
| `crates/gw-verify/` | Standalone checker for the install scripts |
| `keys/` | Committed public keys |

### Decisions

- Signatures are minisign 2 SLH-DSA-SHA2-128s (post-quantum), verified with `minisign-verify`. Detached `.minisig2` files are about 10.6 KB, so signature reads allow 16 KiB and manifests 1 MiB
- Every binary embeds two keys from `keys/`: the current release key and the next key. A missing next key is a compile error. The `test-keys` feature swaps in the test keys under `crates/gw-update/tests/fixtures/keys/` and is never enabled in release builds
- Verification order: size limits, signature by an embedded key that is not revoked, schema, scope, not older than the effective highest-seen version, newer than installed, at most one major version above the installed major, not below the effective floor. Manifests never expire and `released_at` is informational
- Two kinds of manifest share one schema and differ by `scope`: `release` (`manifest.json` and `manifest-github.json`, the same release with https URLs on GitLab and on GitHub) and `woven-bundle` (`woven-bundle.json` inside the server packages, bare file names). A server self-update accepts only `release`; a Woven update accepts both. `verify_bundle` checks the server's own bundle: `woven-bundle` scope and exactly the server's version
- Artifact keys are `<component>-<kind>-<target-triple>`, for example `woven-deb-x86_64-unknown-linux-musl`. Kinds must match the target OS (deb, rpm and tarball on Linux, zip and nsis on Windows). The helper selects the artifact with its root-owned `install-kind` file and its compiled target, never values from a request, so a server cannot make the helper apply a package of another kind
- Bundle-only entries `install-sh`, `install-ps1` and `verifier-<target>` let first installs fetch the scripts and checker from the server. `artifact_for` never returns them and a `release` manifest that lists them fails the schema check
- The server verifies its own bundle at start, in the background (`crates/gw-server/src/woven/bundle.rs`): it opens the bundle folder with the update helper's spool rules (no symbolic links, junctions or hard-linked files), checks `woven-bundle.json` with `verify_bundle` against the helper's revoked keys, then the size and SHA-256 of every listed file. Any failure makes the whole bundle invalid, so nothing is served or offered from it. Every download re-hashes the file through the open handle; a file changed since the check marks the bundle `bundle_changed` until restart. A folder not owned by root or Administrators, or writable by others, is a warning on the Updates page, not a refusal. Hosts, the helper and the install scripts verify the manifest and artifacts again themselves; the server's check only decides what it offers
- First-install downloads (`/woven/v1/install/files/{name}`, see [protocol.md](protocol.md)) are gated by a live enrollment token, admitted without consuming it and capped at 32 requests per token in `enroll_token_downloads`; every refusal is byte-identical to a refused enrollment so the route reveals nothing about tokens
- The two install scripts (`/woven/v1/install/script/install.sh` and `install.ps1`) need no token. They are served from memory as they were verified, with their own rate window and without a download slot. The Add host commands check the script's SHA-256 from the signed-in page before running it as root or Administrator, and never contain the enrollment token (`woven/install_commands.rs`)
- No update host is trusted or pinned: the signature decides, so the same rules hold for GitHub, GitLab and an address an admin sets. Every request is https, follows at most three redirects and checks each hop like the first address ([outbound policy](#outbound-http-ssrf-policy))
- A signature that does not match the manifest is fetched again once, both files together, because a release published between the two requests pairs files of two releases. A second mismatch is refused and alerts; so does a second fetch that fails, so cutting the connection cannot turn a refusal into a mere failed check. Unverified bytes are never used
- A release build checks GitHub first and asks GitLab only when GitHub gives no answer; a refused answer is final ([fallback address](#fallback-address-of-the-update-check)). An address set in `updates.manifest_url` is the only one asked
- Unknown artifact keys, http URLs, URLs with credentials, queries, fragments or dot segments, upper-case or short hashes, zero sizes and versions with build metadata fail the schema check

### Fallback address of the update check

Release builds have two addresses built in: `GW_UPDATE_MANIFEST_URL` (GitHub) and `GW_UPDATE_FALLBACK_MANIFEST_URL` (GitLab). The fallback adds availability and must not turn a refusal into an offer, so every outcome of the first address is either "no answer" or "refused" (`Miss` in `crates/gw-server/src/updates/check.rs`). Only "no answer" leads to the fallback. The dividing question: did the first address supply anything that a security rule turned down? If so, asking elsewhere would hide it.

| Outcome of the first address | Result | Why |
| --- | --- | --- |
| Name not found, connection refused or closed | No answer | Nothing was received |
| TLS failure, such as an untrusted certificate | No answer | The connection ends before any data. Somebody in the middle gains what blocking gives |
| Time limit reached (10 seconds per file while there is a fallback) | No answer | Nothing complete was received |
| HTTP error status, whatever the size of its page | No answer | 404 is normal while a release is not on GitHub yet. The status is read before the size limit applies |
| Body cut off | No answer | The part received is dropped unread. Same as blocking |
| Manifest arrives, its signature gives no answer | No answer | A manifest without a signature claims nothing and is dropped. Alerting would add nothing, because whoever can hold back the signature can hold back both files |
| Signature does not match, twice | Refused | The two files are fetched once more for a release published in between, from the same address |
| Signature does not match, then the second fetch brings nothing, is cut off or is refused | Refused | The mismatch stands, so cutting the connection cannot turn a refusal into "no answer" |
| Malformed or empty signature, unknown or revoked key, schema or scope error, replay, below the floor, major jump | Refused | Verification failed |
| Redirect or name that the outbound guard refuses, or more than three redirects | Refused | The address led to a forbidden destination, which no release host does |
| Manifest or signature over its size limit | Refused | It was an answer, and size is the first verification rule |
| Verified, not newer | Up to date | An answer. A withheld release looks the same (R11) |

- The fallback passes the same fetch rules, verification and trust state, and its refusals alert in the same way
- Releases reach GitLab before GitHub, so a fallback manifest older than a release that a check has already verified is refused as a replay. Otherwise blocking GitHub could swap a known release for an older one from a stale GitLab copy. A known release whose key has been revoked since does not count
- Somebody who blocks GitHub makes the server ask GitLab, which can offer only a signed release that passes every check. Somebody who alters its answers gets a refusal and an alert. Neither gains more than the withheld releases of R11, and withholding by blocking now takes both hosts
- A network that answers GitHub's name with a private or reserved address (a DNS filter) counts as refused and alerts. Set `updates.manifest_url` to the GitLab address there
- Never silent: the check result, the log and the API (`check.source`, `check.fallback_reason`) name the address that answered and why the first did not. When neither answers, one failure names both
- One update never mixes the hosts: it keeps the manifest it was started with and downloads from the addresses in it. A failed download stops before anything is changed and says what to do; it never switches host by itself

Tests: `crates/gw-server/tests/it/update_sources.rs`

### Trust state

- The trust state holds the highest manifest version and the highest `min_version_allowed` seen per signer key ID, revoked key IDs and failed versions. It is updated only from a fully verified manifest (`TrustState::record` takes a `Verified<Manifest>`)
- The authoritative copy lives only in the helper's root- or SYSTEM-only work dir. The service and Woven read the helper's published status (`status/<component>.json` next to the work dirs) for their own pre-checks; a compromised service can rewrite its copy, which only makes its own pre-checks wrong
- Effective highest-seen and floor are maxima over keys that are not revoked. Revoking a key drops every value it recorded, so versions a stolen key pushed up cannot lock out later releases, and the major-jump limit bounds how far it can push them before revocation
- `rollback_allowed` refuses a rollback target below the effective floor

### Key statements

A signed `keys.json` revokes an embedded key. It never adds trust: both keys it names must already be embedded, and the successor must be in a later slot than the revoked key. The signer must be the revoked key itself (planned retirement) or the successor (recovery after a compromise). A stolen current key can therefore retire itself but never revoke the next key.

```json
{"schema": 1, "product": "gameweaver", "revoke_key_id": "<current key ID>", "successor_key_id": "<next key ID>", "issued_at": "<RFC 3339 time>"}
```

### Update records

Records only grow optional fields and readers ignore unknown fields and accept newer `schema` numbers, because after a rollback an older binary reads records a newer one wrote. Attempt phases move `staged -> applied -> confirmed`, or on failure `applied -> restoring -> rolled_back` (`applied -> rolled_back` without a snapshot); a rollback action moves `staged -> restoring -> rolled_back` (`staged -> rolled_back` binary only). Any open phase may become `failed` and `staged` may become `interrupted`. `confirmed` and `rolled_back` need a health report for the expected version, and `rolled_back` after `restoring` needs a successful restore report for the same snapshot. Other jumps are refused.

### Install-time checker

`gw-verify` is the checker the install scripts run on hosts without minisign 2.0+.

- It depends only on `minisign-verify` and std (`crates/gw-verify/tests/it/deps.rs` guards this), forbids unsafe code and embeds the same two keys as `gw-update`
- CLI: `gw-verify verify <file> <signature>` and `gw-verify keys` (prints the version and both key IDs). There is no option for a key, key file or trusted comment, so a caller cannot point it at another key
- `verify` reads at most 1 MiB of the file (manifests and `SHA256SUMS`, never artifacts) and 16 KiB of the signature, and tries the current then the next key. Exit 0 prints the signer key ID; 1 means an invalid signature or a key that is not embedded; 2 means usage, I/O or size errors. Output never includes file contents
- It cannot see revocations, which live in the helper's trust state. The scripts trust a copy of it only through the SHA-256 stamped into them, so a server or registry that serves another binary cannot get it run
- Woven, the server and the helper never run it; they verify with `gw-update`
- `crates/gw-verify/tests/it/agree.rs` checks that both verifiers reach the same verdict and signer on every fixture

### Accepted risk

Manifests do not expire, so an attacker who can intercept the update fetch could withhold newer releases (freeze attack). TLS to the release hosts (GitHub by default, GitLab as the fallback) with system roots and the latest-known release date in the UI mitigate it; the owner accepted the risk for a self-hosted home app and confirmed it on 2026-12-25 for GitHub as the default. It is R11 in [residual-risks.md](security/residual-risks.md), with the other accepted risks of the update channel.
