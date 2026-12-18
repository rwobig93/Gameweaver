# Using the API

Audience: people who install and run Gameweaver.

The server publishes its REST API as an OpenAPI 3.1 document at `/api/openapi.json`. Import it into an API client, or generate a client library with a tool such as `openapi-generator` or `openapi-typescript`.

By default only signed-in users can fetch the document. Set `api.public_spec = true` in the [configuration](configuration.md) to let anyone who can reach the server read it; the document describes the endpoints and fields but contains no data or secrets.

Requests authenticate with the session cookie set by `POST /api/v1/auth/login`. Requests that change state also send the CSRF header named by `csrf.header` in the `GET /api/v1/session` response. Errors are JSON with a `code`, a `message` and a `request_id`; quote the request id when reporting a problem.

Back to the [user guide](README.md).
