# Sign in with an identity provider

Audience: administrators who run Gameweaver.

People can sign in with an account they already have elsewhere: any OpenID Connect (OIDC) provider such as Authentik or Keycloak, or Google, Discord and Spotify. You can add as many providers as you need. This page shows how to register Gameweaver at each provider, how to add the provider in Gameweaver, how provider groups become roles, when a provider sign-in counts as a second factor, and how SSO-only mode works.

Admins manage providers under **Admin > Sign-in providers** (see [administer the server](admin.md#sign-in-providers)) or with the API routes named below, described in the [API reference](api.md). The form asks for the provider type, the name in the address (the slug), the name on the sign-in page, the issuer address, client ID and secret, scopes, claims, the group to role mappings, **Create accounts for new people with a verified email** and **Trust this provider's second factor**.

## Before you start

- Set `http.public_url` in the [config file](configuration.md#settings). Providers send the browser back to an address under it, and sign-in through a provider refuses to start without it
- Use an `https://` public URL. Providers such as Google and Spotify refuse plain HTTP redirect addresses for anything but `localhost`
- You need the Admin role. Only Admins can add or change providers, because a provider decides who can sign in and which roles they get

## Add a provider

Every provider has a short name, its slug, such as `corp` or `google`. The slug is part of the redirect URI, the address the provider sends the browser back to:

```text
<http.public_url>/api/v1/auth/oidc/<slug>/callback
```

For a public URL of `https://gw.example.com` and the slug `corp`, register this exact address at the provider:

```text
https://gw.example.com/api/v1/auth/oidc/corp/callback
```

Then add the provider with `POST /api/v1/identity-providers`:

```json
{
  "slug": "corp",
  "kind": "oidc",
  "display_name": "Company account",
  "issuer": "https://auth.example.com/application/o/gameweaver/",
  "client_id": "<client id from the provider>",
  "client_secret": "<client secret from the provider>"
}
```

The reply includes `redirect_uri`, the address to register. The client secret is stored encrypted. It is never returned, only `client_secret_set: true`, and never written to the [audit log](audit.md). Adding, changing or removing a provider notifies every Admin.

| Field | Default | Meaning |
| --- | --- | --- |
| `slug` | required | Short name in the redirect URI: lowercase letters, digits and dashes |
| `kind` | required | `oidc`, `google`, `discord` or `spotify` |
| `display_name` | required | Name on the sign-in page |
| `enabled` | `true` | Sign-ins are accepted |
| `issuer` | | The provider's issuer URL (`oidc` only). Copy it exactly, including any trailing slash |
| `client_id`, `client_secret` | | The credentials the provider gave you |
| `scopes` | `openid email profile` | Scopes requested. Discord uses `identify email`, Spotify `user-read-private user-read-email` |
| `username_claim` | `preferred_username` | Claim used as the username of a new account (`email` for Google) |
| `groups_claim` | none | Claim listing the user's groups, for [roles from groups](#give-roles-from-provider-groups) |
| `role_mappings` | `[]` | Group-to-role pairs |
| `allow_auto_provision` | `false` | Create an account at the first sign-in; see [link accounts](#link-accounts) |
| `satisfies_mfa` | `false` | The provider's sign-in can count as a second factor (`oidc` and `google` only) |
| `required_amr`, `required_acr` | none | What the provider must report before it counts as a second factor |

To change a provider, send all of its settings with the `version` you read to `PUT /api/v1/identity-providers/<id>`. Leave `client_secret` out to keep the stored secret, or set `clear_client_secret` to remove it. `DELETE /api/v1/identity-providers/<id>` removes the provider and every account link to it.

Changing the client id, the client secret, the issuer, an endpoint, `enabled`, `allow_auto_provision`, `satisfies_mfa`, `required_amr` or `required_acr` needs a second factor entered in the last 10 minutes when your account has one, like other [sensitive changes](security.md#confirm-sensitive-changes). Changing the role mappings needs the same as other role changes.

### Authentik

1. In Authentik, create an OAuth2/OpenID provider of type confidential and an application that uses it
2. Add the redirect URI above as a strict redirect URI
3. Copy the client id, the client secret and the OpenID configuration issuer, for example `https://auth.example.com/application/o/gameweaver/`
4. Add the provider in Gameweaver with `kind` `oidc`. Authentik sends groups in the `groups` claim of the `profile` scope

### Keycloak

1. In your realm, create an OpenID Connect client with client authentication on and the standard flow enabled
2. Add the redirect URI above to the valid redirect URIs
3. Copy the client secret from the client's credentials tab. The issuer is `https://<keycloak host>/realms/<realm>`
4. For groups, add a Group Membership mapper to the client's dedicated scope with the token claim name `groups` and full group path off
5. Add the provider in Gameweaver with `kind` `oidc`

### Google

1. In the Google Cloud console, create an OAuth client ID of type web application under APIs and services, Credentials
2. Add the redirect URI above to the authorized redirect URIs
3. Add the provider in Gameweaver with `kind` `google`. The issuer is fixed to `https://accounts.google.com`

Anyone with a Google account can reach the sign-in. Leave `allow_auto_provision` off unless that is what you want.

### Discord

1. In the Discord developer portal, create an application and open its OAuth2 page
2. Add the redirect URI above under redirects and copy the client id and client secret
3. Add the provider in Gameweaver with `kind` `discord`. Accounts are linked on the Discord user id

### Spotify

1. In the Spotify developer dashboard, create an app with the Web API
2. Add the redirect URI above under redirect URIs and copy the client id and client secret
3. Add the provider in Gameweaver with `kind` `spotify`. Accounts are linked on the Spotify user id

Spotify does not confirm email addresses, so a Spotify sign-in never creates an account. Link it to an existing account instead.

## Link accounts

Gameweaver remembers which account belongs to which provider identity, by the provider's own user id. An email address never links an identity to an existing account, because whoever controls the provider can claim any address.

- **Link an identity to your account:** sign in, then call `POST /api/v1/me/identities/<slug>/link` and open the `redirect_url` it returns. After you sign in at the provider, the identity belongs to your account. Linking needs a fresh second factor when your account has one
- **List and remove links:** `GET /api/v1/me/identities` and `DELETE /api/v1/me/identities/<id>`. An account without a password cannot remove its last link
- **Create accounts at the first sign-in:** with `allow_auto_provision` on, a sign-in by an unknown identity creates an account, but only when the provider says the email address is verified and no account uses that address yet. Otherwise the sign-in fails with `not_linked`. New accounts get no roles except those from [provider groups](#give-roles-from-provider-groups)

## Give roles from provider groups

Set `groups_claim` and `role_mappings` to give roles from the groups the provider reports:

```json
{
  "groups_claim": "groups",
  "role_mappings": [
    { "group": "gameweaver-admins", "role_id": "<Admin role id>" },
    { "group": "gameweaver-operators", "role_id": "<Operator role id>" }
  ]
}
```

At every sign-in through the provider, the account gets each mapped role whose group it is in and loses each mapped role whose group it left. Roles that no mapping names are never touched, so roles given by hand stay. Changes apply at once to every session of the account, without signing anyone out. The last enabled Admin never loses the Admin role this way.

## Count the provider sign-in as a second factor

When your provider already asks for a second factor, Gameweaver can accept it instead of asking for its own code. Turn on `satisfies_mfa` and say what the provider must report:

- `required_amr`: at least one of these authentication methods must be in the ID token's `amr` claim, for example `["mfa"]`
- `required_acr`: the ID token's `acr` claim must equal this value

Set at least one of them: turning on `satisfies_mfa` without either is refused, because any sign-in would then count as a second factor.

| Provider | What to require |
| --- | --- |
| Authentik | `required_amr: ["mfa"]`; Authentik reports `mfa` when the user used an MFA device |
| Keycloak | Add an Authentication Method Reference (AMR) mapper and set reference values on your authenticators, then require one of them, or configure ACR to level-of-authentication mapping and require that `acr` |
| Google | Google does not report how the user signed in; leave `satisfies_mfa` off |

Only `oidc` and `google` providers can vouch for a second factor; Discord and Spotify cannot. A sign-in from a provider that is not trusted, or whose token lacks the required method or class, counts as a password only: roles that [require MFA](security.md#require-it-for-a-role) still ask for Gameweaver's own second factor.

### Confirm yourself with the provider again

An account without a password confirms who it is by signing in at its provider again, for example to set up its own second factor, and an account whose second factor comes only from a trusted provider confirms [sensitive changes](security.md#confirm-sensitive-changes) the same way. Call `POST /api/v1/auth/oidc/<slug>/reauth` and open the `redirect_url`. The provider is asked for a fresh sign-in (`prompt=login`, `max_age=0`). When it reports a sign-in from the last 5 minutes, the session counts as freshly re-authenticated for 5 minutes. This works for every enabled `oidc` and `google` provider, trusted for MFA or not. A fresh sign-in through any provider, Discord and Spotify included, counts as a re-authentication for its first 5 minutes, so an account without a password can set up its second factor right after signing in and is otherwise told to sign in again.

Only a provider trusted for MFA whose token has the required method or class also makes the session's second factor fresh for 10 minutes. Re-authenticating at any other provider never counts as a second factor, so roles that require MFA still ask for Gameweaver's own code.

Discord and Spotify cannot force a new sign-in and report no sign-in time, so their re-authentication is refused with `reauth_unsupported`. `GET /api/v1/me/identities` shows `reauth_supported` for the providers that can do this.

## Sign in with a provider

The sign-in page shows one button per enabled provider: **Sign in with** followed by its name, with the Google, Discord or Spotify logo, or a key for any other OpenID Connect provider. Select it, sign in at the provider and you come back to the page you opened, or to the dashboard.

![Sign-in page](../images/screenshots/login.png)

If the sign-in does not work, the page that you land on says why, in words, and has a **Try again** button:

| Message | What to do |
| --- | --- |
| The account is not linked | Sign in with your username and password, then link the provider from your account (see [link accounts](#link-accounts)), or ask an Admin to allow account creation |
| The sign-in link expired or was already used | Select **Try again** and finish the sign-in without going back |
| The provider could not be reached | Try again later; an Admin can check the provider's address |
| The account is disabled | Ask an Admin |

If your account has its own second factor, the sign-in continues with the code page after the provider.

When a generic OpenID Connect provider sends a `picture` claim and you have no avatar yet, the first sign-in downloads it (https only, through the same vetted client as other outbound requests, within the avatar size limit) and stores it as your avatar after the usual re-encoding. A failed download never blocks the sign-in. Discord and Spotify pictures are not used

## Use SSO-only mode

With the runtime setting `auth.sso_only` on, the sign-in page shows only the provider buttons and no username or password fields. The local sign-in form stays reachable at `/login?local=1`, so Admins can still use a password when a provider is down.

SSO-only mode is a convenience, not a security boundary. The local form still works for anyone who opens that address, and passwords stay valid. To stop password sign-ins for an account, remove its password.

To protect against locking everyone out, the server refuses to turn SSO-only mode on (`409 sso_only_unverified`) until an Admin has signed in or linked an account through an enabled provider.

### Recover from a broken provider

- Sign in at `/login?local=1` with a password
- Turn the mode off with the environment variable `GW_SETTING__AUTH__SSO_ONLY=false`; see [force a setting](configuration.md#force-a-setting-with-the-environment)
- Without any working sign-in, use the commands on the server host in [accounts](accounts.md)

## What the server checks

- The browser that started a sign-in must be the one that finishes it. A random cookie binds the two, the `state` works once and expires after 10 minutes, and PKCE protects the code
- For `oidc` and `google`, the ID token's signature, issuer, audience, expiry and nonce must match. Keys come from the issuer's discovery document and are fetched again when the provider rotates them
- Gameweaver only contacts public addresses. To use a provider on your own network, add its host name or address to `net.allowed_private_hosts`; see [security](security.md#outbound-connections)

## Troubleshooting

The sign-in page receives the reason as `reason=<code>`; the server log has the detail.

| Reason | Cause | Fix |
| --- | --- | --- |
| `oidc_state_invalid` (400) | The sign-in link was used twice, is older than 10 minutes, or was opened in another browser | Start the sign-in again |
| `not_linked` | No account is linked to this identity and no account could be created | Link the identity from a signed-in account, or turn on `allow_auto_provision` |
| `token_rejected` | The provider's answer failed a check, often a wrong issuer or client id | Compare the issuer and client id with the provider, character for character |
| `provider_unavailable` | The provider could not be reached, or its address is private | Check the issuer, and add an internal provider to `net.allowed_private_hosts` |
| `public_url_missing` (409) | `http.public_url` is not set | Set it in the config file |
| `reauth_unsupported` (400) | Re-authentication was started for a Discord or Spotify provider | Use another sign-in method, or link an `oidc` or `google` identity |
