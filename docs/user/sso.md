# Sign in with an identity provider

Audience: administrators

People can sign in with an account they already have: any OpenID Connect (OIDC) provider such as Authentik or Keycloak, or Google, Discord and Spotify

You need the Admin role and `http.public_url` set in the [config file](configuration.md#settings). Use `https`: Google and Spotify refuse plain `http`

## Add a provider

1. Choose a short name for the provider, such as `corp`
2. Register Gameweaver at the provider with this redirect address:

   ```text
   <public url>/api/v1/auth/oidc/<short name>/callback
   ```

3. In Gameweaver, open **Admin > Sign-in providers** and choose **Add provider**
4. Pick the **Provider type** and enter **Name in the address** (the short name), **Name on the sign-in page**, **Client ID** and **Client secret**. For OpenID Connect also **Issuer address**, copied exactly
5. Save, then choose **Test login**

The secret is stored encrypted and never shown. Admins are notified of every change

## Register at your provider

| Provider | Steps |
| --- | --- |
| Authentik | Create a confidential OAuth2/OpenID provider and an application. Add the redirect address as strict. The issuer looks like `https://auth.example.com/application/o/gameweaver/`. Groups come in the `groups` claim |
| Keycloak | Create an OpenID Connect client with client authentication and standard flow. The issuer is `https://<host>/realms/<realm>`. For groups add a Group Membership mapper named `groups`, full path off |
| Google | In Cloud console, create a web application OAuth client ID. Anyone with a Google account can reach the sign-in |
| Discord | In the developer portal, create an application and add the redirect address under OAuth2 |
| Spotify | Create an app with the Web API. Spotify accounts must be linked by hand, never created |

## Link accounts

- Link your own account: **Account > Security**, **Linked identities**, choose **Link** and sign in at the provider. **Unlink** removes it
- To create accounts at first sign-in, turn on **Create accounts for new people with a verified email**. New accounts get only the roles from groups

An email address alone never links to an existing account

## Give roles from groups

1. Edit the provider and set **Groups claim**
2. Under **Group to role mapping**, choose **Add mapping** and pair each group with a role
3. Save

At every sign-in, mapped roles follow the groups. Roles that no mapping names are untouched

## Count the provider as a second factor

For OpenID Connect and Google, **Trust this provider's second factor** can replace Gameweaver's code. The provider must also report what it did, set with `required_amr` or `required_acr` (API):

| Provider | What to require |
| --- | --- |
| Authentik | `required_amr: ["mfa"]` |
| Keycloak | Add an AMR mapper and reference values to your authenticators, or require an `acr` level |
| Google | Reports nothing, so leave this off |

## Use SSO-only mode

1. Sign in or link an account through a provider as an admin
2. Open **Admin > Settings**, under **Danger zone** turn on **Sign in with a provider only**, and apply

The password form is then hidden but still works at `/login?local=1`. This is a convenience, not a security measure

If the provider breaks: sign in at `/login?local=1`, set `GW_SETTING__AUTH__SSO_ONLY=false`, or use the [server host commands](accounts.md#recover-access-from-the-server-host)

## Sign in

Choose **Sign in with** and the provider's name. An account with its own second factor is asked for a code next

![Sign-in page](../images/screenshots/login.png)

## Confirm yourself with the provider

An account without a password proves who it is by signing in at its provider again, for example before it sets up a second factor. Discord and Spotify can do this only right after you sign in; later, sign in again

## Fix problems

A private provider must be in **Allowed private hosts**

| Problem or `reason` code | Fix |
| --- | --- |
| Account not linked (`not_linked`) | Sign in with your password and link the provider, or allow account creation |
| Link expired or used (`oidc_state_invalid`) | Start the sign-in again in the same browser |
| `token_rejected` | Compare the issuer and client ID character for character |
| `provider_unavailable` | Check the issuer address and the private hosts |
| `public_url_missing` | Set `http.public_url` |
| `reauth_unsupported` | Use an OpenID Connect or Google link |

The server log has the details

## API

| Call | Purpose |
| --- | --- |
| `GET`, `POST /api/v1/identity-providers` | List and add |
| `PUT`, `DELETE /api/v1/identity-providers/<id>` | Replace (send `version`) or remove, with its account links |
| `POST /api/v1/me/identities/<name>/link` | Link your account |
| `GET`, `DELETE /api/v1/me/identities[/<id>]` | List and remove links |
| `POST /api/v1/auth/oidc/<name>/reauth` | Confirm yourself again |

Fields: `slug`, `kind` (`oidc`, `google`, `discord`, `spotify`), `display_name`, `enabled`, `issuer`, `client_id`, `client_secret`, `clear_client_secret`, `scopes`, `username_claim`, `groups_claim`, `role_mappings` (`group`, `role_id`), `allow_auto_provision`, `satisfies_mfa`, `required_amr`, `required_acr`

Back to the [user guide](README.md)
