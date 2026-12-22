# Get started

Audience: people who install and run Gameweaver.

This page covers the first sign-in on a new installation. Install the server first (see the install pages in the [user guide](README.md)).

## Create the first admin

1. Open the server's address in a browser. A new installation has no accounts, so every page sends you to the setup page.
2. Read the setup token from the `setup-token` file in the server's data directory. The server also printed it once to standard output on the first start (see [accounts](accounts.md#create-the-first-admin) for where that is per install).
3. Enter the token, an admin username, an email address and a password. The password needs 12 to 128 characters; there are no other rules, so a long phrase works. You can paste into every field and use a password manager or the generate button.
4. Select **Create admin account**. You are signed in and the setup continues with the email step.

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

If you opened a link to a page while signed out, you return to that page after signing in.

If your account has a second factor, the next page asks for the code from your authenticator app or one of your recovery codes. If you lost your password, select **Forgot your password?** and enter your email address. The page shows the same message for every address; when the address belongs to an account, the email holds a link that works once for a limited time.

If your session expires while you work, a window asks you to sign in again and your open page and unsaved entries stay as they are.

While the server allows only identity providers, password sign-in works only from the sign-in address with `?local=1` added (see [sso](sso.md)).

## Next steps

1. Put the server behind a [reverse proxy](reverse-proxy.md) with TLS if you have not yet
2. [Install Woven on a game host](install-woven.md) and enroll it
3. [Create your first game server](first-game-server.md)

Back to the [user guide](README.md).
