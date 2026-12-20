# Using the API

Audience: people who install and run Gameweaver.

The server publishes its REST API as an OpenAPI 3.1 document at `/api/openapi.json`. Import it into an API client, or generate a client library with a tool such as `openapi-generator` or `openapi-typescript`.

By default only signed-in users can fetch the document. Set `api.public_spec = true` in the [configuration](configuration.md) to let anyone who can reach the server read it; the document describes the endpoints and fields but contains no data or secrets.

Requests authenticate in one of two ways:

- The web UI uses the session cookie set by `POST /api/v1/auth/login`. Requests that change state also send the CSRF header named by `csrf.header` in the `GET /api/v1/session` response
- Scripts and other tools use an API token in the `Authorization: Bearer <token>` header. Token requests need no CSRF header

A request that sends both a token and the session cookie is refused with `ambiguous_credentials`. Errors are JSON with a `code`, a `message` and a `request_id`; quote the request id when reporting a problem.

## Create an API token

A token acts as your account, limited to the permissions you pick for it (its scopes). It never holds more than you do: if you lose a permission, your tokens lose it at their next request.

1. Sign in to the web UI. Tokens are created with a signed-in session, never with another token. The **API tokens** section of **Account > Security** does the same as the routes below
2. Send `POST /api/v1/me/tokens` with a name, the scopes and, optionally, a lifetime in days (1 to 365, default 90):

   ```json
   { "name": "backup script", "scopes": ["server.view", "server.backup"], "expires_in_days": 30 }
   ```

3. Copy `value` from the reply. The server stores only a hash of it and shows it once; if you lose it, revoke the token and create another

Each scope is a permission name from `GET /api/v1/permissions/catalog`, and you can only pick permissions you hold, globally or on some server, host or profile. A scope covers the same places your own permission does. If your account has a second factor, creating or revoking a token asks for a code entered in the last 10 minutes (`auth.stepup.tokens`, see [security](security.md#confirm-sensitive-changes)). An account can have 50 active tokens.

### Full-access tokens

A token is full access, or admin level, when its owner has the Admin role and its scopes cover every permission. Creating one still works, but the reply carries a warning in its `warnings` array (always present, empty for other tokens):

```json
{ "code": "token_full_access", "message": "This token has full administrator access. If it leaks, ..." }
```

If a full-access token leaks, whoever holds it has full control of this server and every connected host. Prefer a token with only the scopes it needs, or a service account with a scoped role for automation. Creating such a token is recorded in the audit log with `admin_level: true`, and `GET /api/v1/me/tokens` marks existing ones with `"admin_level": true`. Tokens do not ask for a second factor when used, so this flag is the signal to review them.

Use the token in the `Authorization` header:

```bash
curl -H "Authorization: Bearer <token>" https://<server>/api/v1/me/tokens
```

## Manage your tokens

- `GET /api/v1/me/tokens` lists your tokens with their scopes, expiry, last use and address, and status (`active`, `expired` or `revoked`). It never shows the token itself
- `DELETE /api/v1/me/tokens/<id>` revokes a token at once. Revoking needs a signed-in session
- Disabling an account revokes all of its tokens; enabling it again does not bring them back

Some routes only make sense for a browser session, such as session info, your password and your second factor. A token gets `session_required` there.

## Service accounts

A service account is an account for automation: it has no password, cannot sign in and acts only through its tokens. Holders of `user.manage` manage them:

- `POST /api/v1/service-accounts` with a `username` creates one without permissions. Give it roles and grants like any other account
- `GET /api/v1/service-accounts` lists them
- `POST /api/v1/service-accounts/<id>/tokens` creates a token for it, with the same body as your own tokens. You need every permission the service account has, or the Admin role; otherwise the server refuses with `grant_exceeds_actor`
- `GET /api/v1/service-accounts/<id>/tokens` and `DELETE /api/v1/service-accounts/<id>/tokens/<token id>` list and revoke its tokens

## Account emails and invitations

These routes work with a browser session or, where they need no sign-in, without credentials; see [accounts](accounts.md) for how they behave.

- `POST /api/v1/auth/forgot` and `POST /api/v1/auth/verify-email/resend` take `{"email": ...}` and always answer `202`
- `POST /api/v1/auth/register` takes `{"username": ..., "email": ..., "password": ...}` and answers `404` while registration is off and `202` otherwise, whether or not the name or address is taken
- `POST /api/v1/auth/reset` redeems a password reset token, and `POST /api/v1/auth/verify-email` redeems a confirmation token
- `POST /api/v1/me/email` changes your address and needs a browser session
- `GET` and `POST /api/v1/invitations`, `POST /api/v1/invitations/<id>/resend` and `DELETE /api/v1/invitations/<id>` manage invitations and need `user.manage`; `POST /api/v1/invitations/accept` takes the token, a `username` and a `password`
- Requests that need email fail with `409 smtp_not_ready` for signed-in callers until SMTP is verified

## Keep tokens safe

- Treat a token like a password. Store it in your tool's secret store, not in scripts or repositories
- Tokens have the form `gw_` followed by an 8-character id, `_` and 43 characters of letters and digits. Add the pattern `gw_[0-9A-Za-z]{8}_[0-9A-Za-z]{43}` to your secret scanner so leaked tokens are found
- Wrong tokens are limited per address: after 5 failures in a burst, the address waits 12 seconds or longer before it can try again, up to 15 minutes. This never locks the account itself, so its owner can still sign in
- The audit log records token creation and revocation with the token id, never the token

Back to the [user guide](README.md).
