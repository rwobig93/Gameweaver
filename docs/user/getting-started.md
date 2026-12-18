# Get started

Audience: people who install and run Gameweaver.

This page covers the first sign-in on a new installation. Install the server first (see the install pages in the [user guide](README.md)).

## Create the first admin

1. Open the server's address in a browser. A new installation has no accounts, so every page sends you to the setup page.
2. Read the setup token from the `setup-token` file in the server's data directory. The server also printed it once to standard output on the first start (see [accounts](accounts.md#create-the-first-admin) for where that is per install).
3. Enter the token, an admin username, an email address and a password. The password needs 12 to 128 characters; there are no other rules, so a long phrase works. You can paste into every field and use a password manager or the generate button.
4. Select **Create admin account**. You are signed in and land on the dashboard.

The token works once. After setup the setup page no longer exists (it shows "Page not found") and the token file is deleted. Email is not needed for this step; set it up afterwards (see [email](email.md)). A second factor is optional and can be turned on later.

## Sign in

Open the server's address and enter your username and password. A wrong username and a wrong password give the same message, so the form does not reveal which accounts exist. After too many failed attempts the server asks you to wait.

If you opened a link to a page while signed out, you return to that page after signing in.

While the server allows only identity providers, password sign-in works only from the sign-in address with `?local=1` added (see [sso](sso.md)).

Back to the [user guide](README.md).
