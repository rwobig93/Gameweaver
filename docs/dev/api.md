# REST API documentation

Audience: contributors and maintainers.

The server describes its REST API in an OpenAPI 3.1 document built from the handlers with [utoipa](https://docs.rs/utoipa). The document is committed with the TypeScript types the web app uses, and CI fails when they drift.

## What is generated

| Output | Source | Tool |
| --- | --- | --- |
| `web/src/lib/api/gen/openapi.json` | `#[utoipa::path]` handlers, merged in `crates/gw-server/src/api/openapi.rs` | `cargo run -p gw-server --bin gen_openapi` |
| `web/src/lib/api/gen/schema.d.ts` | `openapi.json` | `openapi-typescript` |
| `web/src/lib/protocol/gen/` | `ts-rs` derives in `crates/gw-protocol` (browser WebSocket and notification types) | `cargo test -p gw-protocol export_bindings` |

REST request and response types come from the OpenAPI document; the WebSocket protocol types stay in `ts-rs`, which is their source. The document is also served at `GET /api/openapi.json` (see [using the API](../user/api.md)).

## Regenerate

```sh
just gen
```

`just gen` runs `scripts/ci/gen.sh`: it clears both output folders, writes the document, exports the protocol bindings, runs `openapi-typescript` and formats the OpenAPI output with Biome. The `ts-rs` output is kept as written (every `cargo test` rewrites it) and is excluded from Biome and ESLint. It needs `cargo`, Node and pnpm and produces the same bytes on every run. Commit the result with the change that caused it.

`lint:codegen-drift` (see [CI](ci.md#generated-files)) runs `scripts/ci/check-codegen.sh`, which regenerates and fails when `git status` shows a difference under the two output folders.

## Document a handler

The route table (`rbac::Routes`) is the source of truth for which routes exist; the document must describe every one. Each feature module:

1. Derives `ToSchema` on the request and response types, and `IntoParams` on query structs (`#[into_params(parameter_in = Query)]`).
2. Annotates each handler with `#[utoipa::path]`: the full path including `/api`, a unique `operation_id` (`<module>_<action>`), a `tag`, `security(("session_cookie" = []))` for every route whose policy needs a session, the success response and the error responses.
3. Lists its handlers in a `Doc` type and adds one `doc.merge(...)` line to `openapi::document`.

```rust
#[derive(OpenApi)]
#[openapi(paths(list))]
pub(super) struct Doc;

/// Every job with its schedule and last run.
#[utoipa::path(
    get,
    path = "/api/v1/jobs",
    operation_id = "jobs_list",
    tag = "jobs",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The jobs", body = Vec<JobView>), Unauthorized, Forbidden),
)]
async fn list(/* ... */) -> Result<Json<Vec<JobView>>, ApiError> { /* ... */ }
```

`crates/gw-server/src/api/jobs.rs` is the reference module. Rules:

- Error responses are the `IntoResponses` types in `openapi.rs` (`BadRequest`, `Unauthorized`, `Forbidden`, `NotFound`, `Conflict`, `RateLimited`); all carry the `ApiErrorBody` shape `{code, message, request_id}`. For a refusal with its own code (`ApiError::Coded`), add a `(status = ..., description = "... (`code`)", body = ApiErrorBody)` row naming the code.
- `openapi::document` adds the `bearer` scheme (API tokens, `Authorization: Bearer gw_...`) next to `session_cookie` on every operation. Operations that need a browser session although their route admits any principal are listed in `SESSION_ONLY` in `openapi.rs`; a bearer token gets 403 `session_required` there. Add an `operation_id` to that list when a new handler must refuse tokens.
- Return typed structs from handlers rather than `serde_json::json!`, so the schema matches the wire.
- An `Option` field that serializes as `null` is marked `#[schema(required = true)]`; one that is skipped when absent is not.
- Secrets use `#[schema(value_type = String, format = Password)]`. Do not add `example` values: the document must not contain sample credentials.
- Types from `gw-protocol` use its `openapi` feature (`cfg_attr` derive), enabled by `gw-server`.

The tests in `openapi.rs` fail when a route has no operation, an operation has no route, an `operation_id` is missing or duplicated, an operation's `security` disagrees with its policy, or an authenticated operation lacks a 401 response.

## Access to the document

`GET /api/openapi.json` needs a signed-in session. Set `api.public_spec = true` to serve it to anonymous callers; the document contains no secrets, but it lists every route.

## List endpoints

`api/list.rs` is the shared shape of list endpoints. An endpoint declares a `ListSpec` (allowlisted `SORT_FIELDS`, `DEFAULT_SORT`, optional `DEFAULT_DIR`, allowlisted `FILTER_KEYS`), takes `ListQuery<Spec>` as an extractor and returns `ListPage<T>` (`items`, `total`, `page`, `per_page`) built with `params.page_of(items, total)`. Document the query with `params(ListDoc)` and name the `filter[key]` parameters in the operation description.

| Parameter | Rule |
| --- | --- |
| `q` | Trimmed, at most 200 characters; empty means absent |
| `sort` | One of the spec's `SORT_FIELDS`, otherwise 400 |
| `dir` | `asc` or `desc`, otherwise 400 |
| `page` | Positive whole number from 1, capped at 1,000,000; otherwise 400 |
| `per_page` | Positive whole number, default 50, capped at 200; otherwise 400 |
| `filter[key]` | Only keys in `FILTER_KEYS`, at most 200 characters; any other parameter is 400 |

`sort` is mapped to a fixed column by the endpoint (`ListParams::sort` is always one of the allowlisted `&'static str`), `dir.sql()` is a fixed keyword, and `q` and filter values are bound as query parameters; none is ever interpolated into SQL.

## Account preferences and avatars

`GET` and `PATCH /api/v1/me/preferences` store one validated JSON document per account in `user_preferences` (`crates/gw-server/src/users/preferences.rs`): theme, gamer mode, motion, navigation state, density, time zone and three custom theme slots. Colors are stored only as lowercase `#RRGGBB`, so a value never reaches the browser as CSS text. The web `ThemeProvider` keeps localStorage as a cache and the account copy is applied once after sign-in (`web/src/features/account/AccountPreferencesSync.tsx`); user changes are saved through `PreferenceSync`.

`PUT /api/v1/me/avatar` takes a multipart `file` field. The format is decided by magic bytes (PNG, JPEG, WebP), the picture is decoded with size and allocation limits, rotated by its orientation tag and written again as a PNG of at most 256 by 256 pixels (`users/avatar.rs`), so metadata, trailing data and SVG never survive. The size limit is the `users.avatar_max_bytes` setting; the route also raises the request body limit through `ROUTE_BODY_LIMITS` in `app.rs`. `GET /api/v1/users/{id}/avatar` serves the stored PNG with `nosniff`, a long private cache and an `ETag`; clients add `?v=<etag>` so a new upload replaces cached copies.

`PATCH /api/v1/me/profile` (`ProfilePatch`, unknown fields refused) changes only the caller's display name: trimmed, 1 to 64 characters, no control characters (`400` otherwise); it writes `UserRepo::set_display_name` and the audit event `user.display_name_change`. On the first sign-in of an account without an avatar, a generic OIDC `picture` claim (`Identity.picture`, https only) is fetched through the SSRF-guarded client, capped at `users.avatar_max_bytes`, passed through `avatar::process` and stored with `put_avatar`; any failure is logged at debug level and the sign-in continues (`auth/oidc/flow.rs`, `adopt_picture`). Discord and Spotify do not supply one.

## Game images

`GET /api/v1/games/{id}/images/{kind}` (`cover` or `header`) serves the image a game shows: the file or link an admin set, else the copy from Steam. The address in the game view (`cover_image.url`, `header_image.url`) carries the version `?v=` and may be cached for a year.

`PUT` on the same path takes a multipart `file` field and answers with the game. The picture is encoded again as a JPEG, a cover at most 600 and a header at most 920 pixels wide, and replaces an earlier upload or link. Errors: 413 `too_large`, 400 `not_an_image`, 400 `too_many_pixels`. `ROUTE_BODY_LIMITS` in `app.rs` allows the larger body; a request that is far too long gets a 413 without a JSON body from that layer. `DELETE` removes the upload or the link and answers with the game, also when there was neither. Both need `game.manage` and are audited as `game.update`.

`api/upload.rs` reads the form for this route and for avatars. A new route for a small upload uses `read_file` and needs an entry in `ROUTE_BODY_LIMITS` and in `MULTIPART_PATHS` (`auth/csrf.rs`).

## Account administration

`api/users_admin.rs` serves `GET /api/v1/users`, `GET /api/v1/users/{id}` and `POST /api/v1/users/{id}/disable` and `/enable`, all behind `user.manage` and the grant ceiling. The list is an in-memory page over `gw-db`'s `UserDirectory` (`repo/user_directory.rs`: accounts with their pending and second-factor state, plus every role assignment, with no password hash selected) using the shared list shape: `q` matches username, display name and email; `filter[role]`, `filter[status]` (`active`, `disabled`, `pending`) and `filter[kind]` (`user`, `service`); sort by `username`, `display_name`, `email` or `created_at`. Other pages that need to pick an account (grant and ownership dialogs) can call it through `UsersApi.find` in `web/src/features/admin/users/api.ts`, as long as the caller holds `user.manage`.

`GET /api/v1/users/lookup?q=` is the least-privilege lookup for those dialogs for callers without `user.manage`. It returns `[{id, display_name}]` only, matches the display name (at least 2 characters, `400` otherwise), skips service, disabled and pending accounts, sorts by name and caps the answer at 10. It answers `403` unless the caller holds `user.manage`, `role.manage`, `server.permissions`, `host.permissions` or `profile.permissions` globally or on some entity (`api/users_admin.rs`). Use `PeopleApi.lookup` and `UserPicker` in `web/src/features/people/`.

## Permission summaries

`GET /api/v1/servers/{id}/permissions` and `GET /api/v1/hosts/{id}/permissions` (policy: `View` on the entity, `404` for anyone who cannot see it) return `PermissionSummary { owner, admin, verbs }` from `api/permission_summary.rs`: the verbs of that entity's kind that the caller holds there through global, scoped and inherited grants, so the UI can hide controls up front. It is advice for the UI; each action route still checks the grant. The summary is refetched on the entity's `resync_required` topic query.

## Server and host details

`ServerView.degraded_steps` holds the keys of the launch steps that are down while the primary runs. The value is stored by the `server_state` handler (`servers/events.rs`, `GameServerRepo::set_degraded_steps`, the `game_servers.degraded_steps` column holding the comma-joined keys, `''` when none) and read by `GET /api/v1/servers/{id}`; list responses leave it empty. `HostDetail.warnings` (`[{kind, message}]`) comes from the stored inventory and `HostDetail.certificate_expires_at` from the host's newest unrevoked Woven certificate.

`ServerView.missing_values` names what the game needs to start and the server lacks ([values the game needs](game-definitions.md#values-the-game-needs)), `generated_passwords` the passwords that can be shown, and `value_help` what the game says about its values. Lists leave the three empty.

### Generated passwords

`PUT /api/v1/servers/{id}/secrets/{kind}` takes `{"value": null, "generate": true}` to make a password up. `POST /api/v1/servers/{id}/secrets/{kind}/reveal` answers `{"value"}` with `no-store`, only for a password Gameweaver made up; one that a person typed answers 409 `password_not_shown`. It needs `server.edit` (the verb that may replace the password), a browser session and step-up (`auth.stepup.secrets`), and is audited as `server.secret.reveal` without the value.

`GET /api/v1/users/{id}` adds `manageable`, true when the caller passes the grant ceiling for that account; the web pages use it to hide actions. Disabling goes through `Accounts::set_disabled` (sessions and API tokens end, the revocation is published so live sockets close), is refused with 409 for the caller's own account and with 409 `last_admin` for the only enabled Admin, asks for step-up (`auth.stepup.users_roles`) and is audited as `user.disable` and `user.enable`. Password and second-factor resets, role assignment, invitations and service accounts keep their own routes.

`GET /api/v1/audit` also filters by exact `request_id` and `outcome`, which the troubleshooting page uses to look up a request id.

## Watches

`GET`, `PUT` and `DELETE /api/v1/servers/{id}/watch` and `/api/v1/hosts/{id}/watch` (`api/watches.rs`) read, start and stop the caller's watch and answer `WatchView { watching, owner }`. They need `server.view` or `host.view` on the entity (404 when the caller cannot see it, 403 for non-account principals); `owner` is true when the caller owns the entity, who is notified without a row, so `watching` stays what the caller stored. PUT is idempotent. Rows live in `server_watches` and `host_watches` (`gw_db::repo::watches::WatchRepo`); they are read when an event fires (see [realtime](realtime.md#notification-channels)).

## Currency and host allotment

- `GET /api/v1/games/{id}/catalog-link/preview`, `POST` and `DELETE /api/v1/games/{id}/catalog-link` link a game to a catalog entry and unlink it; a write to the default profile of a linked game answers 409 `game_linked` (`api/catalog_link.rs`, [games that follow a catalog](game-definitions.md#games-that-follow-a-catalog))
- `POST /api/v1/catalog/builtins/add-all {include_removed}` (`game.manage`) starts a run of the job `catalog.add_all` and answers 202 with its `run_id`, 409 while one goes on. An entry of `GET /api/v1/catalog/builtins` has `removed` when somebody deleted its game (`api/builtins.rs`, [games that are added](game-definitions.md#games-that-are-added))
- `text_origins` of a game says where its description, developers, publishers and genres come from (`steam`, `catalog`, `edited`, or null for an empty one); it is null for a local game. Sending one of them empty with `PATCH /api/v1/games/{id}` brings the text of the source back ([texts of a game](game-definitions.md#texts-of-a-game))
- `GET /api/v1/catalog/status` (`settings.manage`) says which game catalog is in use and how the last sync went; `GET /api/v1/catalog/updates` (`game.manage`) lists the entries that wait, with the reason and the servers the caller can see; `POST /api/v1/games/{id}/catalog-update {digest}` accepts one that changes paths, 409 `catalog_update_held` for anything else (`api/catalog_sync.rs`, [catalog sync](game-definitions.md#catalog-sync)). The job `catalog.sync` starts through the jobs API
- `GET /api/v1/games/{id}/discovery` lists install discovery reports and `launch_missing_for` (the supported OSes whose default profile has no launch step); `POST .../discovery/scan {server_id}` queues a `discovery_scan` (202, needs `game.manage` and `server.view`); `POST .../discovery/{report_id}/preview` and `/accept` take `{launch?: {path, key, args}, program?: {step, path}, configs: [{path, key, content?}], shared_profile_id?, expected_version}` and change the shared profile when one is named, else the default profile, or for a game that follows a catalog the scanned server's own profile; the preview names it in `profile_id` and `profile_kind` (accept needs that profile's version and answers 412 `version_conflict` when stale, 409 `report_decided` for a decided report, 409 for an existing launch step, key or path); `POST .../dismiss` drops a report. `missing_programs` of a report names the launch steps whose program is not in the folder, and `program` replaces one of those. Chosen paths must be suggestions of the report and the result passes `ProfileRules::check_default` (`api/discovery.rs`, `catalog/discovery.rs`)
- `GET /api/v1/me/currency` returns the caller's balance and ledger; `POST /api/v1/users/{id}/currency/adjust` (`user.manage`) changes a balance by -1,000,000 to 1,000,000, never 0; `GET` and `PUT /api/v1/games/{id}/currency-cost` read and set a game's cost (`game.view`, `game.manage`). Out-of-range amounts get 400 `validation`; a create or ownership transfer the balance cannot cover gets 402 `insufficient_currency`; an ownership transfer (`POST /api/v1/servers/{id}/owner`, `owner_id` of `PATCH /api/v1/hosts/{id}`) gets 409 `conflict` when another request changed the owner first, and nothing of it is kept; adjusting while `currency.enabled` is off gets 409 `currency_disabled` (`api/currency.rs`)
- `GET /api/v1/activity` (`api/jobs_activity.rs`) takes `filter[state]` (`open` or states separated by commas), `filter[since]` (`1h` to `8760h`, on the time of the last change) and `filter[lookups]=false` (leave out the kinds that only read from a host); rows carry `host_name` and `server_name`, null when the caller cannot see the entity. `filter[state]` of `GET /api/v1/servers` takes several states separated by commas. The dashboard figures are the totals of these filters
- `GET /api/v1/servers/create-options` lists per host `eligible` and `reason` (`no_permission`, `disabled`, `os_unsupported`, `os_unknown`, `offline`, `no_free_ports`, `server_limit`, `user_limit`, `not_enough_ram`, `not_enough_disk`, `not_enough_cpu`) with `cost` and `affordable`. `passwords` lists the ones the game says something about, and `game_token` when the game takes one, each with `required`, `generated`, `help` and `url`. `game_default` of a setting is what the game gets while it stays empty. Public hosts are listed for every signed-in session; private hosts only for accounts that can see them
- `GET /api/v1/hosts/{id}/allotment` (`host.view`) returns `visibility`, `max_servers`, `max_servers_per_user`, the three reserves and `usage` (`servers`, `users`); `PUT` (`host.manage`) replaces them, audited as `host.allotment_update`. Switching private to public needs `"confirm_public": true` (400 `validation` without it). `GET /api/v1/hosts` and `/hosts/{id}` carry `visibility`. A create the host cannot take is refused with 409 `host_server_limit`, `host_user_limit`, `host_not_enough_ram`, `host_not_enough_disk` or `host_not_enough_cpu` (`api/host_allotment.rs`, `hosts/availability.rs`)

## IP rules

- `GET /api/v1/ip-rules` (`settings.manage`) returns `rules` (optionally filtered by `action` and `source`), `enabled`, `allowlist_mode`, and the caller's `your_ip` and `your_ip_local` as the server resolved them, and `local_bypassed_last_hour`, the requests from local clients the rules did not apply to
- `POST /api/v1/ip-rules` (`settings.manage`, step-up `auth.stepup.users_roles`) adds a manual rule from `cidr`, `action`, `reason` and `expires_in_secs` (60 to 31,536,000 or null); it answers 201 with the stored, normalized rule. 400 `validation` for a bad range, reason or expiry; 409 `ip_rule_exists`, `ip_rule_limit` (1,000 manual rules) or `ip_rule_locks_out_caller` unless `confirm_lockout` is true. An automatic block of the same range is replaced
- `DELETE /api/v1/ip-rules/{id}` (`settings.manage`, step-up `auth.stepup.users_roles`) removes a manual or automatic rule; 404 for an unknown id and 409 `ip_rule_locks_out_caller` unless `?confirm_lockout=true`
- Every change is audited (`ip_rule.create`, `ip_rule.delete`) and applies at once (`api/ipfilter.rs`); the design is in [security-accounts.md](security-accounts.md#ip-rules)

## Woven bundle and installers

- `GET /api/v1/updates/woven-bundle` (`system.update`, `api/woven_bundle.rs`) returns `WovenBundleView`: `source` and `release_fallback` (the two settings), `status` (`verifying`, `verified`, `missing`, `invalid`) with `reason`, `expected_version` and the verified `version`, `artifacts` (`key`, `file_name`, `size`, `sha256`), `location` (`source` `boot_config` or `install_kind`, `install_kind`, `path`), `verified_at`, `warnings`, and `fallback_hosts` with `fallback_reason`, the hosts whose current target comes from the release fallback
- `POST /api/v1/hosts/enrollments` (`host.enroll`, `api/hosts_enroll.rs`) returns `HostEnrollmentView` once: the token, `commands` for a host that has Woven installed, and `install` with the one-line install commands per source (`woven/install_commands.rs`). `install.server` is `ready`, `verifying` or `unavailable`; `install.release` is `ready` or `unavailable`, with `github` and `gitlab` null when this build knows no such address, is not a release or has no verified bundle. An IPv6 `woven.public_host` gives no install commands, because `install.sh` takes none. `default_source` is `updates.woven_source`, which a caller with only `host.enroll` cannot read elsewhere. No command contains the token.
- `GET /api/v1/hosts/woven-installers` (`host.enroll`, `api/woven_installers.rs`) returns `WovenInstallersView`: the bundle `status` and `reason`, `version`, the manifest and signature file names, and `files` with `role` (`woven`, `update_helper`, `install_script`, `verifier`), `os`, `kind`, `target`, `file_name`, `size` and `sha256`. Files are listed only while the bundle is verified
- `GET /api/v1/hosts/woven-installers/{name}` (`host.enroll`) downloads one of them, or `woven-bundle.json` and its signature, as an attachment for offline copies; 409 `bundle_unavailable` while the bundle is not verified, 404 for any other name, 503 `install_busy` with `Retry-After` when the download slots are taken. Artifact downloads are audited as `host.installer_download`

## Woven updates

- `POST /api/v1/hosts/{id}/woven-update` (`host.manage` on the host, step-up `auth.stepup.updates`, `api/woven_updates.rs`) takes `version` and `confirm_previously_failed` and answers 202 `WovenUpdateQueued` (`host_id`, `command_id`, `version`, `source` `server`, `release` or `release_fallback`). The host's target is resolved again (`crate::woven::updates::Pusher`); 409 `update_target_changed` when it is another version, `update_unavailable` with the target reason (including `up_to_date` and `newer_than_target`), `update_previously_failed` without the confirmation, `woven_update_in_progress` while one is open. Each push is audited as `host.woven_update` with `version`, `from_version`, `source`, `artifact_key`, `command_id` and `reason`
- `POST /api/v1/hosts/woven-update` takes `host_ids` (1 to 500, duplicates once) and `version`; every host is authorized first (404 or 403 and nothing queued), then each is `queued` or `skipped` with `code`, `reason` and `message` in `WovenUpdateBulkResult`; failed versions are always skipped
- `GET /api/v1/updates/woven-auto-rollout` (`system.update`, `api/woven_auto_rollout.rs`) returns `WovenAutoRolloutView`: `enabled`, `source`, `version`, `settle_delay_secs`, `batch_size`, the open or newest `rollout` (`state`, `settle_until`, `pause_reason`, `hosts` with `state`, `batch`, `reason`, `command_id`, `attempts`) and `preview`, every host as a rollout would treat it now
- `POST /api/v1/updates/woven-auto-rollout/resume` and `/cancel` (`system.update`, step-up) answer 204, or 409 `not_paused` and `no_rollout`; audited as `update.woven_auto_rollout_resume` and `update.woven_auto_rollout_cancel`
