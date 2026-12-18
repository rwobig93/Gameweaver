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
- Return typed structs from handlers rather than `serde_json::json!`, so the schema matches the wire.
- An `Option` field that serialises as `null` is marked `#[schema(required = true)]`; one that is skipped when absent is not.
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
