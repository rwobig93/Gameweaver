# Accounts and access

Audience: people who install and run Gameweaver

This page shows how to protect accounts and limit who can reach the server. See also [secrets and keys](secrets.md) and [game isolation](game-isolation.md)

## Change your password

1. Open **Account > Security**
2. Under **Password**, enter your current and new password
3. Choose **Change password**

Your other sessions are signed out. Passwords have 12 to 128 characters

## Second factor

A second factor asks for a code from an authenticator app when you sign in. It is optional unless a role you hold requires it

### Turn it on

1. Open **Account > Security**
2. Under **Two-factor authentication**, choose **Set up two-factor authentication**
3. Confirm your current password
4. Scan the QR code with your app, or type the key in
5. Enter the code and choose **Turn on two-factor authentication**
6. Save the recovery codes, tick **I have saved these codes** and choose **Continue**

Each recovery code signs you in once if you lose your app. They are not shown again

Turning the second factor on or off signs out your other sessions

### Turn it off

Under **Two-factor authentication**, enter a code from the app or a recovery code and choose **Turn off two-factor authentication**. You cannot while a role requires it

### Require it for a role

1. Open **Admin > Roles** and open the role
2. Turn on **Require MFA for holders of this role** and choose **Save**

Only an admin can. It applies at once: holders without a second factor can only set one up until they have

### Confirm sensitive changes

With a second factor, some actions ask for a code entered in the last 10 minutes. This is called step-up

An admin chooses which on **Admin > Security**, under **Ask for a fresh code**:

| Group | Setting | Asks before |
| --- | --- | --- |
| Users and roles | `auth.stepup.users_roles` | Account, role and grant changes, password reset links, IP rules and security settings |
| Updates | `auth.stepup.updates` | Applying and rolling back updates, changing update settings, updating Woven |
| API tokens | `auth.stepup.tokens` | Creating and revoking tokens |
| Hosts | `auth.stepup.hosts` | Adding and removing hosts |
| Stored secrets | `auth.stepup.secrets` | Steam accounts, email server credentials and sign-in providers |

All are on by default

### Reset someone's second factor

1. Open **Admin > Users** and open the account
2. Choose **Reset MFA**

This signs the account out everywhere. Only an admin can reset an admin. Without web access, use [`gw-server admin reset-mfa`](accounts.md#reset-the-second-factor)

## Manage your sessions

**Account > Security** lists every browser signed in to your account under **Sessions**. Choose **Revoke** to end one, or **Log out everywhere**

A session ends after 30 minutes without use or 7 days after sign-in

## Sign in through identity providers

Add or remove your links under **Linked identities** on **Account > Security**. You cannot remove the last way to sign in. To set up providers, see [sign in with an identity provider](sso.md)

To create tokens for scripts, see [API tokens](api.md#create-an-api-token)

## Limit which addresses can reach Gameweaver

IP rules allow or deny client addresses for the web page and the API. They do not apply to the Woven port

### Add a rule

1. Open **Admin > IP rules** (needs `settings.manage`)
2. Choose **Add rule**
3. Enter the **Address or range**, such as `192.0.2.0/24`, and pick **Allow** or **Deny**
4. Add a reason and an expiry if you like

If the rule would lock you out, you get a warning and must confirm with **Add anyway and lose access**

**Your address** at the top of the page shows the address the server sees

### How a request is decided

1. A browser on the server host itself always gets in
2. A deny rule refuses, even if an allow rule matches too
3. Once any allow rule exists, only allowed addresses get in
4. Everyone else gets in

A refused address gets `403 forbidden`, and its live consoles close

### Behind a reverse proxy

List the proxy in `http.trusted_proxies` and make it send `X-Forwarded-For`. See [reverse proxy](reverse-proxy.md)

A proxy on the server host that sends no forwarding header makes everyone look local, so no rule applies. The IP rules page shows how many requests bypassed the rules this way

### Automatic blocks

An address with more than 20 failed sign-ins or registrations in 10 minutes is blocked for 1 hour. Repeat offenders are blocked longer, up to 24 hours. Choose **Unblock** on the IP rules page to end a block early

| Setting | Default |
| --- | --- |
| `security.autoblock.enabled` | on |
| `security.autoblock.threshold` | 20 failures |
| `security.autoblock.window_secs` | 600 |
| `security.autoblock.block_secs` | 3600 |
| `security.autoblock.max_block_secs` | 86400 |

### Recover access from the server host

Run one of these on the server host. Add `--config <path>` if your config file is elsewhere

Allow your address and lift its automatic blocks:

```bash
gw-server ip-rules allow 203.0.113.25
```

Remove the automatic blocks only:

```bash
gw-server ip-rules clear --auto-only
```

Remove every rule:

```bash
gw-server ip-rules clear
```

List the rules:

```bash
gw-server ip-rules list
```

In Docker, start the command with `docker exec <container>`. On Windows, use an elevated PowerShell

Other ways in:

- Browse from the server host, for example through `ssh -L 7080:127.0.0.1:7080 <server-host>` (not with Docker)
- Set `GW_SETTING__SECURITY__IP_RULES__ENABLED=false` and restart. Remove it to apply the rules again

## Sign-in protection

- There is no default password
- A failed sign-in does not reveal whether the account exists
- Repeated attempts are slowed down, up to 15 minutes. Accounts are never locked for good
- Disabling an account ends its sessions and tokens at once
- Use an `https://` public address. With `http://`, passwords, the setup token and the sign-in cookie can be read on the way
- The Docker compose example publishes the web port over plain HTTP to your network, and ports that Docker publishes usually bypass `ufw`. See [plain HTTP with Docker](install-server-docker.md#plain-http)

## Outbound connections

When the server contacts another service, such as an identity provider or an image host, it refuses addresses on your own network. To allow one, add it under **Allowed private hosts** (`net.allowed_private_hosts`): a host name, `*.lan`, an address or a range. Link-local addresses are always refused. Proxy environment variables are ignored

## Open the Woven port

Hosts connect to the server on TCP port 7443. Allow it inbound on the server. Hosts need no open ports

```bash
sudo ufw allow 7443/tcp
```

On Windows, in an elevated PowerShell:

```powershell
New-NetFirewallRule -DisplayName "Gameweaver Woven" -Direction Inbound -Protocol TCP -LocalPort 7443 -Action Allow
```

Behind a proxy, pass the port through unchanged. See [Woven port passthrough](reverse-proxy.md#woven-port-passthrough)

Back to the [user guide](README.md)
