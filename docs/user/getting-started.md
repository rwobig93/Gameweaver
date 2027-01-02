# Get started

Audience: people who install and run Gameweaver.

This page creates the first admin, sets up email and signs you in. Install the server first: [Docker](install-server-docker.md), [Linux](install-server-linux.md) or [Windows](install-server-windows.md).

## Create the first admin

1. Open the server's address in a browser. A new installation has no accounts, so every page sends you to the setup page
2. Get the setup token (table below)
3. Enter the token, a username, an email address and a password of 12 to 128 characters
4. Select **Create admin account**. You are signed in and the setup continues with email

| Install | Where the setup token is |
| --- | --- |
| Linux | `sudo cat /var/lib/gameweaver/setup-token` |
| Windows | `%ProgramData%\Gameweaver\data\setup-token` |
| Docker | `docker compose logs gameweaver`, from the first start |

The token works once. After setup the setup page no longer exists (it shows "Page not found") and the token file is deleted. A second factor is optional and can be turned on later.

## Set up email

Gameweaver sends invitations, password resets and address confirmations by email, so the second step of the setup asks for your mail server (see [email](email.md) for the fields).

1. Enter the SMTP server, port, encryption, the account name and password if the server needs them, and the address the emails are sent from.
2. Select **Validate** to check the settings. The result lists each stage (settings, DNS lookup, connection, encryption and sign-in) with what passed or failed. Nothing is sent.
3. Check the address in **Send test email to** (it starts as your own), then select **Send test email**. The settings are saved first.
4. When the server accepts the message, **Finish** unlocks. Select it to land on the dashboard.

To postpone the step, select **Do this later**. Your admin account works as usual and a banner on the dashboard reminds you until the settings are verified. Invitations stay off until then.

If your mail server has a private or self-signed certificate, paste its CA certificate into **Relay CA certificate**. The switch **Trust all certificates (no verification)** skips the check entirely, so anyone on the network path can pretend to be your mail server; use it only on a network you trust.

## Sign in

Open the server's address and enter your username and password. A wrong username and a wrong password give the same message, so the form does not reveal which accounts exist. After too many failed attempts the server asks you to wait.

![Sign-in page](../images/screenshots/user-sign-in.png)

If you opened a link to a page while signed out, you return to that page after signing in.

If your account has a second factor, the next page asks for the code from your authenticator app or one of your recovery codes. If you lost your password, select **Forgot your password?** and enter your email address. The page shows the same message for every address; when the address belongs to an account, the email holds a link that works once for a limited time.

If your session expires while you work, a window asks you to sign in again and your open page and unsaved entries stay as they are.

While the server allows only identity providers, password sign-in works only from the sign-in address with `?local=1` added (see [sso](sso.md)).

## Use Gameweaver over plain HTTP

A new server listens on the server machine only (the [Docker compose example](install-server-docker.md#plain-http) already publishes it to your network). To open it from other machines without a [reverse proxy](reverse-proxy.md), set both keys in `server.toml` and restart the server:

```toml
[http]
bind = "0.0.0.0:7080"
public_url = "http://192.0.2.10:7080"
```

`public_url` is exactly the address you type in the browser: the same scheme, name or IP address and port. If it does not match, the sign-in and setup pages say so.

Plain HTTP sends passwords and session cookies unencrypted, so use it only on a network you trust. For anything else, use HTTPS.

## Next steps

1. Put the server behind a [reverse proxy](reverse-proxy.md) with TLS if you have not yet
2. [Install Woven on a game host](install-woven.md) and enroll it
3. [Create your first game server](first-game-server.md)

Back to the [user guide](README.md).
