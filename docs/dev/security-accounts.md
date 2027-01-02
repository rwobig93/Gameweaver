# Sign-in, authorization and IP rules

Audience: developers and coding agents. Who may do what: passwords, sessions, second factor, API tokens, identity providers, permission checks and IP rules. Encryption, host channel, outbound traffic and updates: [security.md](security.md).

## Authentication and sessions

User-facing behavior is in [docs/user/security.md](../user/security.md) and [docs/user/accounts.md](../user/accounts.md). This section covers the design and the contracts other features build on.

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
- `crates/gw-server/src/audit/` - `AuditSink`, `AuditEvent` (`mod.rs`), the durable `DbAuditSink` (`sink.rs`), field diffs and redaction (`diff.rs`), retention (`retention.rs`)
- `crates/gw-db/src/repo/users.rs`, `crates/gw-db/src/repo/sessions.rs` - accounts, reset tokens, the setup claim and sessions

### Decisions

| Concern | Choice | Why |
| --- | --- | --- |
| Password hash | Argon2id v19 PHC string, default m=64 MiB, t=3, p=1; floor m=19 MiB, t=2 enforced by config validation | OWASP floor; parameters travel with the hash so a changed config rehashes at the next sign-in |
| Unknown account | Verify against a dummy hash computed with the live parameters, and run the same pending-registration lookup as for an existing account (with an id no account has) | Sign-in timing does not reveal whether an account exists |
| Session id | 256 random bits in the cookie; only its SHA-256 is stored | A database copy cannot be replayed as cookies |
| Cookie | `__Host-gw_session`, `Secure; HttpOnly; SameSite=Lax; Path=/` when `public_url` is `https://`; `gw_session` without `Secure` on plain HTTP, flagged by `insecure_cookie` in `GET /api/v1/session` | `__Host-` blocks subdomain cookie injection; Lax keeps top-level OIDC callbacks working |
| Lifetimes | Idle 30 min, absolute 7 days, checked by string comparison of fixed-width UTC timestamps; `last_seen_at` is written at most once a minute | No per-request write storm on SQLite |
| Rotation | `rotate_in` replaces the id hash in place on password change; sign-in always creates a new session and deletes the one presented | Defeats fixation and keeps the absolute expiry |
| CSRF | `X-GW-CSRF: 1` on `POST`, `PUT`, `PATCH`, `DELETE` under `/api/`; a body must be `application/json`; `Origin`, when sent, must equal `public_url` (or the `Host` when unset); `Sec-Fetch-Site: cross-site` is refused | The custom header forces a CORS preflight the server never answers |
| Throttle | Per IP (IPv6 by /64): burst 5, one per 12 s. Per account, attempts in flight and failures: burst 10, one per minute. A violation blocks for the refill time doubled per repeat, capped at 15 min | Backoff instead of lockout, so an attacker cannot lock a victim out for long |
| Setup race | `setup_claim` has a singleton primary key inserted in the same transaction as the admin | Of two concurrent setups exactly one commits |
| Randomness | Tokens and salts come from the OS CSPRNG through `getrandom` | aws-lc's CPU jitter entropy setup can abort the process on Windows when it first runs under CPU load; secret-bearing values use the OS generator |

### Use the session from a feature

Take `CurrentSession` as a handler argument; it returns 401 without a valid session and caches the lookup for the request:

```rust
async fn handler(State(state): State<AppState>, current: CurrentSession) -> Result<Json<Value>, ApiError> {
    // current.user, current.session, current.key
}
```

`CurrentSession` only proves who the caller is. Permission checks go through `Authz`; see [Authorization](#authorization). `MaybeSession` tolerates anonymous callers and is only for `Policy::Public` routes such as sign-out.

### Revoke sessions

Anything that changes credentials or disables an account deletes the affected rows inside its own transaction with `SessionRepo::delete_for_user_in`, then calls `Sessions::published_user_revocation` after the commit. Role and grant changes never end, revoke or rotate a session; they apply live through the grant cache (see [Authorization](#authorization)). Long-lived connections subscribe with `state.auth.hub.subscribe()` and receive `SessionRevoked::{Session, User, Rotated}`. Revocations made by the recovery CLI run in another process and only reach the database, so connections must also re-check their session periodically.

### Throttle a new route

Call `state.auth.throttle.hit_ip(Scope::..., ip)` for every attempt, then reserve the account before checking the credential with `reserve_account(Scope::..., account)` (or `reserve_accounts` for several keys, such as account and session, all or nothing). The returned `Attempt` counts as a failure while the check runs: call `succeed()` on a right credential, `fail()` on a wrong one, and `release()` only when the credential was never judged (for example a database error). Dropping it unsettled keeps it counted. Never check the limit and record the failure in separate steps, because concurrent requests from many addresses all pass a read-only check. Take the address from the `ClientIp` extractor only, never from headers.

### Accept uploads

The CSRF middleware refuses `multipart/form-data` except under the prefixes in `MULTIPART_PREFIXES` in `auth/csrf.rs`. Upload routes add their prefix there.

### Audit

Call `state.auth.audit(AuditEvent::new(action, actor)...)` from a handler or service. Events never carry passwords, tokens or hashes.

- Every event sets `.summary(...)`: one sentence naming the object and the changed fields. `tests/it/audit_summaries.rs` scans the source and fails for an event without one. Build it with `audit::summary` (`audit/summary.rs`): `label` for any name or path a person chose, `changed` for the list of changed fields, `command_word` for console and RCON commands. Never put a secret, token, password, file content or environment value in `summary` or `changes`, and never a command argument in `summary`; `changes` of console and RCON commands hold the whole command after `redact` (`servers/console.rs`)

- `DbAuditSink` (`audit/sink.rs`) is the server's sink. `record` writes the `gw_audit` log line and pushes onto a bounded queue (4096) that one writer task drains in batches of up to 128 rows per transaction, retrying a failed batch twice. A full queue drops routine events and counts them (`dropped()`); security events (`AuditEvent::is_security`: any non-success outcome and the `auth.`, `user.`, `role.`, `grant.`, `token.`, `mfa.`, `setting.` and `ip_rule.` prefixes) wait up to 2 s on a helper task instead. `shutdown()` flushes and stops the writer and runs before the database closes
- The recovery CLI runs in its own process and uses a `DbAuditSink` next to the stderr sink, flushed before exit, so its rows land in the same table
- `LogAuditSink` and `StderrAuditSink` remain for tests and tools without a database; `FanoutAuditSink` combines sinks
- Field changes go through `audit::diff::diff(entity, &before, &after)`. Secret fields are redacted by name: `ENTITY_SECRETS` lists them per entity type (add a line when an entity gets a secret field), and any field whose name contains `password`, `secret`, `token`, `hash`, `rcon`, `sealed` and similar is redacted regardless. The sink runs `diff::scrub` over `changes` again as a last defense. `diff::secret_changed(field)` builds the changes of a replaced secret when only the fact matters
- The request id is attached from a task-local set by `telemetry::request_context`; events created outside a request carry none
- Stored text is escaped (`escape_text`) and capped; the table has no CHECK on `actor_type` or `outcome`, schema changes are additive only (nullable columns or tables), and a trigger refuses `UPDATE`. `INSERT ... ON CONFLICT (id) DO NOTHING` lets a restore re-append rows
- The recovery CLI is stored as actor type `system` with display `local-cli`; unauthenticated callers use type `anonymous`
- Retention: `audit.retention_days` (default 365, `0` keeps everything), applied by `AuditRetention` (`audit/retention.rs`) at start and every 6 hours, recording `audit.purge`
- The route guard records `authz.denied` for every 403 from a route policy. Refusals raised inside handlers are audited with a specific action where they happen (for example `Rbac::refuse`); a handler that returns 403 itself should do the same
- `GET /api/v1/audit` (`api/audit.rs`, `audit.read`) pages with `cursor` (the last id, time-ordered `UUIDv7`); the repository is `gw-db/src/repo/audit.rs`

### Recovery CLI trust boundary

`gw-server admin` works on the database directly, so host access is the trust boundary: anyone with the config file, the data directory and database write access can take over any account, and with the KEK can also open every sealed secret, including second-factor secrets once they are stored. Password reset itself needs no KEK.

### Browser WebSocket

The WebSocket upgrade takes the session from the cookie only and never from the URL. Because browsers send cookies on cross-site WebSocket handshakes and cannot add the CSRF header, `Origin` must be present and equal the origin of `http.public_url` (the `Host` when unset), and `Sec-Fetch-Site: cross-site` is refused. A socket is bound to its session: sign-out, sign-out-everywhere, password change and account disable close it with code 4401; a rotated session id moves it to the new id; and each socket re-checks its session every 15 seconds without counting as session activity, so revocations made by the recovery CLI or another instance also close it. Messages and frames are limited to 64 KiB, a connection holds at most 64 subscriptions, 16 sockets per account and 1024 in total are admitted, inbound messages are rate limited, and idle sockets close after 60 seconds.

### Second factor (TOTP)

- The gate runs on every request in `rbac::routes` from live enrollment plus `EffectiveGrants.require_mfa`, so role changes apply without signing anyone out. Exempt routes use `Policy::Enrollment` or `Policy::SecondFactor`; logout is always allowed.
- Sessions record `mfa_satisfied`, `mfa_verified_at` and `mfa_enrollment_required`. A successful verification rotates the session id; confirming or disabling MFA ends the account's other sessions.
- TOTP secrets are 20 random bytes from `getrandom`, sealed through `SecretStore` and bound to `user_mfa.totp_secret_id`; a trigger removes orphaned secrets. Recovery codes are stored as domain-separated SHA-256 and compared in constant time.
- Replay protection is an atomic `last_used_step` update with one step of skew. Attempts are throttled with `Scope::Mfa` per address, account and session.
- Step-up asks only accounts with MFA for a verification within the last 10 minutes; `auth.stepup.*` writes need the Admin role plus a fresh code. Identity-provider sign-ins satisfy MFA only when the provider is trusted and its `amr` or `acr` claims match.
- Open WebSockets are closed with code 4403 when MFA becomes required; the session stays valid. `mfa.*` audit events are security events; gate refusals are not audited, to avoid flooding the log.
- Starting an enrollment (`POST /api/v1/me/mfa/totp/begin`) proves ownership of the account first. An account with a password must send it, checked with `Passwords::verify` under `hit_ip` and `reserve_account` on `Scope::PasswordChange`; a wrong or missing password is a 400 validation and a denied `mfa.enroll_begin` audit event. An account without a password needs `sessions.reauthenticated_at` within `REAUTH_MAX_AGE` (5 minutes), else 403 `reauth_required`. `reauthenticated_at` is set when a provider sign-in creates the session and by the provider re-authentication callback; `mfa_verified_at` does not count.

### API tokens

- Tokens look like `gw_<8-character id>_<43-character secret>` (256 bits from `getrandom`). Only the SHA-256 of the whole token is stored, compared in constant time and looked up by the id.
- On every request a token's grants are the owner's cached grants intersected with the token's scopes (`EffectiveGrants::restricted_to`); levels, ownership and Admin survive only when the scopes cover all their verbs. Grant changes apply live.
- Only `Authorization: Bearer` counts. Bearer requests skip the `X-GW-CSRF` header but keep the `Origin`, `Sec-Fetch-Site` and JSON checks; a request with both a bearer token and a session cookie is refused with 400 `ambiguous_credentials`; session-bound handlers answer 403 `session_required` to bearer requests.
- Minting and revoking need a browser session, the target-account ceiling and step-up (`tokens` group). Lifetimes are 1 to 365 days (default 90), with at most 50 active tokens per account.
- Failed bearer attempts are throttled per address (`Scope::Token`); the owner's account is never locked. Disabling an account revokes its tokens in the same transaction.
- `sessions.cleanup` deletes tokens (and their scopes) that expired or were revoked more than 90 days ago; the audit log keeps the history.
- Audit actions `token.create`, `token.revoke` and `token.auth` (denied) carry the token id, never the token.
- A token that keeps the owner's Admin role (its scopes cover every verb) is admin level: minting returns a `token_full_access` warning, token lists flag `admin_level`, and the `token.create` audit summary notes `admin_level`. Tokens still skip step-up; the UI must show the warning and ask for an acknowledgment.

### Account emails

- Reset, confirmation and invitation tokens are 256-bit OS-random, stored as SHA-256, single use and short-lived (30 minutes for an emailed reset, 24 hours for confirmation and email change, 7 days for an invitation), and travel only as sealed outbox secrets. Admin-issued and CLI reset links keep 1 hour.
- `POST /api/v1/auth/forgot` and `/auth/verify-email/resend` answer `202` before any lookup, whether or not the account exists, and are throttled per client address (`Scope::Mail`) and per target address (3 per 30 minutes, surplus dropped silently). Anonymous callers get the same answer when SMTP is not ready; Admins get `409 smtp_not_ready`.
- Invitations obey the grant ceiling when created and again when accepted, against the inviter's current verbs, and need a fresh second factor in the `users_roles` step-up group.
- An email change needs the password, applies only after the new address confirms, revokes the account's other sessions and notifies the old address.
- `POST /api/v1/auth/register` answers `404` while closed (setting off or `auth.sso_only` on) and otherwise `202` before any lookup, whether or not the name or address is taken. It is throttled per client (`Scope::Mail`) and per address (3 per 30 minutes, surplus dropped). The account is created in the background only when SMTP is verified and both are free, and nothing is mailed to an existing address. It has no roles and is blocked from signing in by a `pending_registrations` row; a blocked sign-in is verified like any other and answers and throttles as a wrong password. The pending-registration lookup runs on every sign-in, also for unknown names, so the existing and unknown paths make the same hash and database work. Confirming through `verify-email` clears the row, and `sessions.cleanup` removes accounts still pending after 24 hours. Enabling `auth.registration_enabled` is Admin-only and needs verified SMTP (`409 smtp_not_ready`).

## Authorization

User-facing behavior is in [docs/user/permissions.md](../user/permissions.md). Every API route is deny by default: a route without a declared policy is refused, and a principal without a matching grant is refused.

### Where the code lives

- `crates/gw-server/src/rbac/catalog.rs` - the verb catalog and entity levels; append new verbs here
- `crates/gw-server/src/rbac/routes.rs` - `Routes` builder, the route table and the guard middleware
- `crates/gw-server/src/rbac/policy.rs` - `Policy` per route and `decide`, the single allow, deny or hide decision
- `crates/gw-server/src/rbac/principal.rs` - `Principal`, `EffectiveGrants`, the `Authz` and `Authorized<V>` extractors
- `crates/gw-server/src/rbac/scope.rs` - `Scope`, `ScopeKind` and the `EntityLookups` registry
- `crates/gw-server/src/rbac/ceiling.rs` - the grant ceiling: nobody confers or acts beyond their own grants
- `crates/gw-server/src/rbac/cache.rs` - per-user grant cache with a TTL of at most 30 s and `invalidate`
- `crates/gw-server/src/rbac/manage.rs` - `Rbac`: role, assignment, grant and ownership changes, `grant_owner_in`, `Rbac::target_account`
- `crates/gw-server/src/api/roles.rs`, `crates/gw-server/src/api/grants.rs` - the `/api/v1` routes
- `crates/gw-db/src/repo/roles.rs`, `crates/gw-db/src/repo/grants.rs` - `roles`, `role_permissions`, `user_roles` and `grants`

### Decisions

| Concern | Choice | Why |
| --- | --- | --- |
| Route coverage | Modules return `Routes`, which records a `Policy` per method and path; the guard looks up `MatchedPath` and refuses (403, logged as an error) any route missing from the table. `tests/it/authz_routes.rs` compares the router's paths with the table | A forgotten check fails closed and fails a test |
| Check order | Disabled account, then Woven principal (never passes user verbs), then global verbs, then grants on the entity and its host, then deny | One function, `rbac::policy::decide`, behind every check |
| Not found or forbidden | The caller gets 404 when it cannot view the entity, 403 when it can view it but lacks the verb | Entity ids do not leak |
| Admin | The built-in Admin role; holders get every verb, including verbs added later, without stored rows. Replaces the `users.is_admin` column, which the RBAC migration copies into `user_roles` and drops | One mechanism for every permission check |
| Last Admin | Removing the Admin role or disabling an account locks the Admin role row, then refuses with 409 `last_admin` if no other enabled user account would hold it; service accounts do not count | Concurrent removals cannot both pass |
| Ceiling | `rbac::ceiling`: conferred verbs must be held by the actor at that scope; the Admin role and the Admin level need Admin (or ownership for the level); acting on another account needs a superset of its grants | Delegated managers cannot escalate or take over stronger accounts |
| Live changes | Role assignments, role edits and deletions, and global and entity grants never end, revoke or rotate a session; the writer drops the affected cache entries after its transaction commits, so the same session's next request is allowed or denied under the new grants. Open WebSockets re-authorize each subscription and every delivered event through the grant cache; role and grant changes apply to the next event and end only the affected subscriptions (`unsubscribed`), the user stays signed in and no session revocation is published. | Permission changes apply without signing anyone out; a session id carries no privileges because grants are resolved per request |
| Caching | `EffectiveGrants` load once per request, so a request already in flight finishes with the grants it started with. The cross-request cache keeps an entry at most 30 s (`cache::MAX_TTL`); every change made by this process drops it after the commit, and a load that overlaps an invalidation is not cached. Long-lived connections re-check grants through the cache instead of keeping the ones they started with. Every cache invalidation is also published on a change feed (`GrantCache::subscribe`) that wakes open sockets; `EventBus::access_changed` uses the same invalidation. A change written by another process is picked up when the cached entry expires (at most 30 seconds). | Immediate within one process; another server process on the same database applies a change at most 30 s after the commit |

### Protect a new route

Declare the route with its policy instead of calling `Router::route`:

```rust
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/servers", list, Policy::Authenticated)
        .post("/v1/servers/{id}/start", start, Policy::Scoped(&[Verb::ServerStart]))
}
```

- `Policy::Global(verb)` routes take `Authorized<verb::Name>`; the extractor checks the verb before the handler runs
- `Policy::Scoped(verbs)` routes take `Authz`, resolve the entity (404 if missing) and call `authz.authorize(verb, Some(&scope))`; servers pass `Scope::server(id).on_host(host_id)` so host grants apply
- List endpoints filter rows with `authz.can_view` or `authz.grants.verbs_at`
- New verbs go at the end of the `verbs!` list in `rbac/catalog.rs`, with the scopes and levels that include them
- A feature that creates an entity calls `rbac::manage::grant_owner_in` in the same transaction and registers an `EntityLookup` for its kind on `state.rbac.entities`
- A change that affects grants outside `Rbac` calls `rbac::cache::invalidate`
- When a handler takes `CurrentSession`, add its operation id to `openapi::SESSION_ONLY` so the OpenAPI document does not offer bearer auth for it.

### Act on another account

Endpoints that change another account (password reset, second-factor reset, session reset, disable, email change) call `Rbac::target_account(&authz, id, action, ip)` first. It returns 404 for an unknown account and 403 `grant_exceeds_actor`, audited as denied, when the actor's grants are not a superset of the target's.

## IP rules

User-facing behavior, the settings and the recovery commands are in [docs/user/security.md](../user/security.md#limit-which-addresses-can-reach-gameweaver). This section covers where the filter sits and the decisions behind it.

### Where the code lives

- `crates/gw-server/src/http/ipfilter.rs` - `enforce` middleware, `RuleSet` and `Verdict`, `IpFilter` (rule snapshot, hit counters, failure log, clock), automatic blocks, settings, the refresher task (`start`)
- `crates/gw-server/src/client_ip.rs` - `ClientIpResolver` and `IpNet` (parsing, normalization, containment)
- `crates/gw-server/src/api/ipfilter.rs` - `GET`, `POST /api/v1/ip-rules` and `DELETE /api/v1/ip-rules/{id}` (`settings.manage`), the lockout guard
- `crates/gw-server/src/cli_ip_rules.rs` - `gw-server ip-rules list|clear|allow`
- `crates/gw-db/src/repo/ip_rules.rs` - the `ip_rules` table
- `web/src/features/admin/ip-rules/` - the admin page

### Request path

`enforce` is the outermost layer after the security headers, request context, header redaction and trace span, and runs before the body limit, the CSRF check, routing, session lookup and the authorization guard (see [architecture.md](architecture.md#request-path-of-the-browser-listener)). It only sits on the browser listener; the Woven listener authenticates hosts by client certificate instead. With no rules stored, or `security.ip_rules.enabled` off, it passes every request without resolving the address.

### Client address behind a reverse proxy

`enforce` calls `AppState::client_ip.resolve(peer, headers)`, the resolver every other feature uses; it never reads forwarding headers itself. Only a peer inside `http.trusted_proxies` may name the client: the right-most `X-Forwarded-For` entry that is not a trusted proxy wins (`Forwarded: for=` when no `X-Forwarded-For` is present), so a client cannot prepend an address, and an unparsable entry keeps the proxy's address. Headers from any other peer are ignored and set `proxy_misconfigured` (the Admin banner, `setup.proxy_misconfigured` in `GET /api/v1/session`) with a warning in the log at most once a minute. Addresses are compared in canonical form, so an IPv4-mapped IPv6 peer matches IPv4 rules.

### Decisions

| Concern | Choice | Why |
| --- | --- | --- |
| Local exemption | A client passes every rule when its resolved address is loopback and no `X-Forwarded-For` or `Forwarded` header was sent | Keeps the host a recovery path; a same-host proxy missing from `trusted_proxies` forwards remote clients from loopback with a header, so they never count as local |
| Precedence | Local, then deny (manual or automatic), then allowlist mode; deny wins over allow | Deny by default: a deny can carve a range out of an allowed network, and no allow rule can lift a block |
| Missing peer address | Refused once any rule exists | Fail closed; production always attaches `ConnectInfo` |
| Refusal body | `403` with the generic `forbidden` code and message | Says nothing about the rules or the address |
| Mapped ranges | An IPv4-mapped IPv6 range with a prefix under 96 is rejected at parse time (`IpNet::from_str`, `IpNet::with_prefix`) | Peers are canonicalized to IPv4 before matching, so such a range could neither match its own address nor be read as IPv4 without widening it; rejecting never changes what a rule matches |
| Rule storage | One row per `(cidr, action)`, `cidr` normalized (host bits cleared, IPv4-mapped IPv6 as IPv4) | Equal ranges compare and deduplicate; matching never depends on how a range was typed |
| Rule cache | An `Arc<RuleSet>` snapshot swapped after every API change and every 10 s refresh, which also flushes hit counters and deletes expired manual rules and automatic rules expired more than a day ago | No database read per request; changes from the CLI process apply within one refresh; expiry is checked against the clock on each request, so it is exact |
| Automatic blocks | Login failures (wrong credentials or throttled) and refused registrations (`400`, `429`) are counted per address, IPv6 per /64, in a sliding window kept in memory (at most 50,000 addresses); the failure past the threshold upserts a deny for the address's `/32` or `/64` | Failures are counted in the API handlers after the sign-in throttle decided, so one place sees both; the per-/64 key matches the throttle's keying |
| Repeat offenders | The automatic row is kept for a day after it expires; a new block within that day doubles the last block's length, up to `security.autoblock.max_block_secs` | Persistent attackers get longer blocks without a separate history table |
| Exemptions from automatic blocks | Local clients and addresses covered by a manual allow rule; at most 10,000 live automatic blocks | Avoids blocking the operator's own network through a shared NAT; bounds memory and matching cost under a botnet |
| Lockout guard | Every API change is simulated against the caller's resolved address; a change that turns the caller from admitted to refused needs `confirm_lockout` and is audited as confirmed | The UI warns before the change applies; the server check covers API clients and races |
| Recovery | Local clients, `gw-server ip-rules` (database writes picked up on the next refresh) and `GW_SETTING__SECURITY__IP_RULES__ENABLED=false` | Each works when the others cannot: no shell on the host, no direct loopback access, or a damaged rule table |
| Audit | `ip_rule.create`, `ip_rule.delete`, `ip_rule.auto_block` (actor `system` `ip-autoblock`), `ip_rule.clear` (CLI); the `ip_rule.` prefix counts as security for the audit queue | Rule changes survive a full audit queue like other access-control changes |

An open browser WebSocket keeps the address it connected from and is closed with code 1008 (`address refused`) at its next periodic check (15 seconds) once a rule refuses that address (`http::ipfilter::refuses`, which does not count hits).

Creating or removing a rule needs a fresh second factor in the `users_roles` step-up group and notifies the Admins; changing any `security.*` setting needs the same and counts as security-relevant (admin notice, security audit flag). Requests from local clients are counted per minute over the last hour while rules are in effect (`IpFilter::local_bypassed`) and shown on the IP rules page, because a same-host proxy that sends no forwarding header makes every visitor local.

### Tests

- `crates/gw-server/src/http/ipfilter.rs` and `client_ip.rs` unit tests: precedence, expiry, normalization, /64 keying, the failure window and doubling
- `crates/gw-server/tests/it/ip_rules.rs`: deny and allowlist enforcement before routing, spoofed forwarding headers from untrusted peers, trusted-proxy forwarding, the 21st failure creating a block that expires on time on a paused clock, the lockout guard, input validation, the CLI against a running refresher, and the `authz_cases` rows
- `crates/gw-server/tests/it/ip_rules_local_proxy.rs` (captures the log, nextest only): a forwarded request from loopback in allowlist mode is refused, raises `proxy_misconfigured` and logs the warning
- `crates/gw-db/tests/it/ip_rules_repo.rs`: `IpRuleRepo` conformance on both backends

## Identity providers

- The browser flow uses PKCE `S256`, a state bound to the browser cookie (single use, 10 minutes, stored only as hashes), a nonce derived by HMAC from the cookie key and the state, and an exact redirect URI from `http.public_url`. Any failed callback consumes the state.
- ID tokens are accepted only with `RS256`, `ES256` or `EdDSA`, verified with `jsonwebtoken` on `aws-lc-rs` against a JWKS taken only from the issuer's discovery document (cached 1 hour, refetched on an unknown `kid` with a 30 second cooldown), with issuer, audience, expiry and nonce checks.
- Accounts are never linked by email. Auto-provisioning needs a verified, unused email and grants no default roles; group-to-role mapping touches only the mapped roles, never removes the sole enabled Admin, and applies live through the grant cache.
- Provider sign-ins create sessions only through `Sessions::create_with(.., SignIn::IdentityProvider { .. })`, so the MFA gate applies. A provider satisfies MFA only when it is trusted, names `required_amr` or `required_acr` (a provider with neither is refused and never counts) and the token's `amr` or `acr` matches; Re-authentication (`prompt=login`, `max_age=0`, `auth_time` within 5 minutes) is offered for every enabled OIDC or Google provider and proves presence, which unlocks second-factor enrollment; only a provider trusted for MFA whose token matches the required `amr` or `acr` also makes the second factor fresh. Discord and Spotify cannot force a re-login, so a fresh sign-in through them is the re-authentication.
- A generic OIDC `picture` claim is fetched only on the first sign-in of an account without an avatar, over https through the SSRF-guarded client, within the avatar size limit and re-encoded by `avatar::process`; failures never affect the sign-in.
- Client secrets are sealed through `SecretStore`, never returned and redacted from the audit log; credential changes (including `enabled`, `allow_auto_provision` and the MFA trust fields) need step-up (`secrets` group), mapping changes need the `users_roles` group, and every change notifies the Admins. `auth.sso_only` is a convenience, not a security boundary: the local form stays reachable with `local: true`.

Back to the [developer guide](README.md).
