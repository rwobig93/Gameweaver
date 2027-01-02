# Administer the server

Audience: people who run a Gameweaver server

Open **Admin** to manage the server. You see only the pages your permissions allow

| Page | Task | Guide | Needs |
| --- | --- | --- | --- |
| **Settings** | Change server settings and banners | [below](#change-settings) | `settings.manage` |
| **Email** | Set up the mail server | [email](email.md) | `settings.manage` |
| **Notification channels** | Send alerts to a webhook or Discord | [notifications](notifications.md#send-alerts-to-a-webhook-or-discord) | `settings.manage` |
| **Sign-in providers** | Add single sign-on | [sso](sso.md) | `settings.manage` |
| **Users** | Invite and manage accounts | [accounts](accounts.md#manage-a-user) | `user.manage` |
| **Roles** | Create roles | [permissions](permissions.md#manage-roles) | `role.manage` |
| **Security** | Choose which actions ask for a code | [security](security.md#confirm-sensitive-changes) | Admin |
| **IP rules** | Allow or deny addresses | [security](security.md#limit-which-addresses-can-reach-gameweaver) | `settings.manage` |
| **Audit**, **Troubleshooting** | See who did what | [audit](audit.md) | `audit.read` |
| **Jobs** | Run and schedule background jobs | [jobs](jobs.md) | `jobs.manage` |
| **Updates** | Update and roll back | [updates](updates.md) | `system.update` |

![Users page with seven accounts and their roles](../images/screenshots/admin-users.png)

To back up Gameweaver itself, see [back up and recover](backup-and-recovery.md)

## Find a setting

Type in **Filter this page** at the top of a settings or admin page. Only the fields that match stay, by name, key, description or value. Passwords and other secrets are never matched by their value. A field that is shown stays while you change it, until you change the filter text

On pages with several sections, such as **Settings**, **Email** and **Updates**, the sections are closed at first. Select a title to open one, or choose **Expand all** or **Collapse all**. A section with an unsaved change or a failed save opens by itself. So does a section with something you must not miss, such as a running update or a warning; it cannot be closed while that applies

The pages for roles, IP rules and notification channels have a search box for their list

## Change settings

1. Open **Admin > Settings**
2. Open a section, or type in the filter, and change the values you need
3. Choose **Save changes**

Nothing is applied unless every value is valid. **Restore default** resets a value on the next save. **Discard changes** drops your edits

![Settings page with the general settings](../images/screenshots/admin-settings.png)

A setting fixed by an [environment variable](configuration.md#force-a-setting-with-the-environment) is read-only. Some settings need a restart, and some only an admin can change. All settings are listed in [configuration](configuration.md)

### Danger zone

These settings are kept apart. Change one, then choose **Apply danger zone changes** and confirm:

| Setting | Effect |
| --- | --- |
| Sign in with a provider only | Hides the password form. See [SSO-only mode](sso.md#use-sso-only-mode) |
| Allow self-registration | Lets people [create accounts](accounts.md#let-people-register) |
| Allowed private hosts | Lets the server [contact your network](security.md#outbound-connections) |
| Apply IP rules | Turns [IP rules](security.md#limit-which-addresses-can-reach-gameweaver) on or off |

## Banners

1. Open **Admin > Settings** and find **Banners**
2. Turn on the top or bottom banner, pick a level and write the text
3. Choose **Save changes**

Everyone signed in sees it. Text may use links (`https`, `mailto`), bold, italic and code, up to 2048 bytes. Info banners can be dismissed; warnings and errors cannot

## Proxy warning

A banner that says the reverse proxy is probably missing from `trusted_proxies` means client addresses are wrong. Fix it as in [reverse proxy](reverse-proxy.md), then restart the server

Back to the [user guide](README.md)
