# Using the API

Audience: people who script Gameweaver

The API does everything the web page does, and more. Its OpenAPI 3.1 description is at `/api/openapi.json`; import it into an API client or a code generator. Only signed-in users can read it unless you set `api.public_spec = true` in the [configuration](configuration.md)

## Create an API token

A token acts as you, limited to the permissions you pick (its scopes)

1. Open **Account > Security**
2. Under **API tokens**, find **New token**
3. Enter the **Token name**, lifetime (1 to 365 days) and permissions. Permissions are grouped and named by what they allow, as in the role editor, with their id underneath
4. Choose **Create token**
5. Copy the token. It is not shown again

Use it in a header:

```bash
curl -H "Authorization: Bearer <token>" https://<server>/api/v1/me/tokens
```

Choose **Revoke** next to a token to end it

With a second factor, creating or revoking a token asks for a fresh [code](security.md#confirm-sensitive-changes). An account can have 50 active tokens. A token loses a permission as soon as you do

Expired and revoked tokens are removed from the list 90 days later. The [audit log](audit.md) keeps their history

## Keep tokens safe

- Treat a token like a password: keep it in a secret store, not in scripts or repositories
- Pick only the scopes you need
- A token marked **Full admin access** controls the server and every host if it leaks. It never asks for a second factor
- For secret scanners, tokens match `gw_[0-9A-Za-z]{8}_[0-9A-Za-z]{43}`
- Wrong tokens are slowed down per address

## Service accounts

For automation that should not depend on a person, [create a service account](accounts.md#create-a-service-account)

| Call | Purpose |
| --- | --- |
| `GET`, `POST /api/v1/service-accounts` | List and create |
| `GET`, `POST /api/v1/service-accounts/<id>/tokens` | List and issue tokens |
| `DELETE /api/v1/service-accounts/<id>/tokens/<token id>` | Revoke |

All need `user.manage`, and you need every permission the account has

## Your tokens by API

Creating and revoking need a signed-in browser session, not a token

| Call | Purpose |
| --- | --- |
| `POST /api/v1/me/tokens` | `{"name": "backup script", "scopes": ["server.view", "server.backup"], "expires_in_days": 30}` |
| `GET /api/v1/me/tokens` | List with scopes, expiry and last use |
| `DELETE /api/v1/me/tokens/<id>` | Revoke |

## Requests and errors

- Browser sessions sign in with `POST /api/v1/auth/login` and send the CSRF header named by `GET /api/v1/session` on changes. Tokens need neither
- Sending a token and a session cookie together is refused (`ambiguous_credentials`)
- Some routes need a session and answer `session_required` to a token
- Errors are JSON with `code`, `message` and `request_id`. Quote the request id when you report a problem

Each task page lists its routes in an API section at the end

Back to the [user guide](README.md)
