# Documentation coverage

Audience: contributors and maintainers.

This page maps every user-visible feature to the user guide section that explains it and to the screenshot that shows it, and lists the known gaps. Update the table in the same merge request that adds or changes a feature ([conventions](conventions.md)); the merge request template asks for it.

## Link check

`scripts/ci/check-docs.sh` keeps the docs correct and runs as the `lint:docs-links` job ([CI](ci.md#documentation-links)). It needs no network and checks:

- Every relative link and image in `README.md`, `CONTRIBUTING.md`, `AGENTS.md`, `SECURITY.md` and `docs/**/*.md` points at an existing file or directory
- Every `#anchor` is a heading of the target Markdown file, using GitLab heading ids (lowercase, spaces become hyphens, punctuation is dropped, repeated headings get `-1`, `-2`)
- Every `docs/user/...` or `docs/dev/...` page that the web sources in `web/src` name exists, with a valid anchor

```bash
bash scripts/ci/check-docs.sh            # offline link, image and anchor check
bash scripts/ci/check-docs.sh external   # report external links that do not answer; never fails
```

The external check runs only in scheduled pipelines (`lint:docs-external-links`, allowed to fail). The offline check is a small awk program instead of lychee because the pipeline image ships neither lychee nor a way to install it without network access; it covers the same internal links and anchors. Links in code blocks and inline code are examples and are not checked.

## Feature map

Cells that say `none` point at a numbered gap below. Command-line installs have no screen, so they have no screenshot.

| Feature | User guide section | Screenshot |
| --- | --- | --- |
| Sign in and first-run setup | [Sign in](../user/getting-started.md#sign-in), [Create the first admin](../user/getting-started.md#create-the-first-admin) | ![Sign-in page](../images/screenshots/user-sign-in.png) |
| Password reset | [Reset a forgotten password](../user/accounts.md#reset-a-forgotten-password) | none (gap 1) |
| Second factor | [Second factor](../user/security.md#second-factor) | none (gap 1) |
| Single sign-on | [Add a provider](../user/sso.md#add-a-provider) | none (gap 1) |
| App shell and navigation | [Find your way](../user/getting-around.md#find-your-way) | ![Dashboard](../images/screenshots/overview-dashboard.png) |
| Small screens | [Small screens](../user/getting-around.md#small-screens) | ![Favorite servers on a phone](../images/screenshots/user-dashboard-phone.png) |
| Searching, filtering and sorting lists | [Lists](../user/getting-around.md#lists) | ![Servers page](../images/screenshots/user-servers.png) |
| Keyboard and screen readers | [Keyboard and screen readers](../user/getting-around.md#keyboard-and-screen-readers) | none (gap 1) |
| Themes, Gamer Mode and motion | [Choose a theme](../user/themes.md#choose-a-theme) | ![Themes page](../images/screenshots/user-themes.png) |
| Account settings and avatar | [Change your profile](../user/accounts.md#change-your-profile), [Change display options](../user/accounts.md#change-display-options) | ![Themes page](../images/screenshots/user-themes.png) |
| Dashboard | [Dashboard](../user/getting-around.md#dashboard) | ![Dashboard of a player](../images/screenshots/user-dashboard.png) |
| Hosts list and enrollment | [Add a host](../user/hosts.md#add-a-host), [Install Woven with one command](../user/install-woven.md#install-woven-with-one-command), [Enroll a host](../user/install-woven.md#enroll-a-host) | ![Hosts page](../images/screenshots/admin-hosts.png) ![Add host dialog](../images/screenshots/admin-add-host.png) |
| Host inventory and live metrics | [What a host reports](../user/hosts.md#what-a-host-reports), [Check a host](../user/hosts.md#check-a-host) | ![Host overview](../images/screenshots/admin-host-detail.png) |
| Host sharing, visibility and limits | [Sharing and limits](../user/hosts.md#sharing-and-limits) | none (gap 1) |
| Woven install and update | [Install with a downloaded script](../user/install-woven.md#install-with-a-downloaded-script), [Woven updates for hosts](../user/updates.md#woven-updates-for-hosts) | none (gap 1) |
| Activities and Steam Guard codes | [States](../user/activity.md#states), [Enter a Steam Guard code](../user/steam.md#enter-a-steam-guard-code) | none (gap 1) |
| Game catalog and Steam sync | [Find a game](../user/games.md#find-a-game), [Game catalog](../user/catalog.md), [Steam sync](../user/games.md#steam-sync) | ![Games page](../images/screenshots/admin-games.png) |
| Game detail and versions | [Manage versions](../user/manual-games.md#manage-versions) | ![Version files dialog](../images/screenshots/admin-version-files.png) |
| Manual games and URL version checks | [Check a URL for new versions](../user/manual-games.md#check-a-url-for-new-versions) | ![Version files dialog](../images/screenshots/admin-version-files.png) |
| Profiles and effective configuration | [Change settings](../user/profiles.md#change-settings) | ![Profile editor](../images/screenshots/admin-profile.png) |
| Profile import and export | [Import and export](../user/profiles.md#import-and-export) | none (gap 1) |
| Create-server wizard | [Create the server](../user/first-game-server.md#create-the-server) | ![Last wizard step](../images/screenshots/user-create-review.png) |
| Server lifecycle and detail page | [Start, stop and restart](../user/game-servers.md#start-stop-and-restart) | ![Server overview](../images/screenshots/overview-server.png) |
| Server settings and launch values | [Change settings](../user/game-servers.md#change-settings) | ![Config tab](../images/screenshots/user-server-config.png) |
| Ports and reachability | [Ports and firewall](../user/game-servers.md#ports-and-firewall) | none (gap 1) |
| Console and RCON | [Read the console](../user/console-and-files.md#read-the-console) | ![Server console](../images/screenshots/overview-console.png) |
| Metrics and logs | [Metrics and logs](../user/game-servers.md#metrics-and-logs) | ![Metrics tab](../images/screenshots/user-server-metrics.png) |
| Backups and restore | [Back up now](../user/backups.md#back-up-now), [Restore a backup](../user/backups.md#restore-a-backup) | ![Backups tab](../images/screenshots/user-backups.png) |
| File manager | [Manage files](../user/console-and-files.md#manage-files) | ![Files tab](../images/screenshots/user-files.png) |
| Mods | [Install a Workshop mod](../user/mods.md#install-a-workshop-mod) | none (gap 1) |
| Scheduled tasks | [Add a task](../user/schedules.md#add-a-task) | none (gap 1) |
| Admin settings and banners | [Change settings](../user/admin.md#change-settings) | ![Settings page](../images/screenshots/admin-settings.png) |
| Users and roles | [Manage a user](../user/accounts.md#manage-a-user), [Manage roles](../user/permissions.md#manage-roles) | ![Users page](../images/screenshots/admin-users.png) ![Roles page](../images/screenshots/admin-roles.png) |
| Audit log | [Find an event](../user/audit.md#find-an-event) | ![Audit event](../images/screenshots/admin-audit.png) |
| Background jobs | [Background jobs](../user/jobs.md#run-a-job-now) | none (gap 1) |
| IP allow and deny lists | [Add a rule](../user/security.md#add-a-rule) | none (gap 1) |
| Email (SMTP) | [Set up and test](../user/email.md#set-up-and-test) | none (gap 1) |
| Notifications and channels | [Read notifications](../user/notifications.md#read-notifications), [Send alerts to a webhook or Discord](../user/notifications.md#send-alerts-to-a-webhook-or-discord) | none (gap 1) |
| Currency and server costs | [Set what a game costs](../user/currency.md#set-what-a-game-costs) | none (gap 1) |
| API tokens and service accounts | [Create an API token](../user/api.md#create-an-api-token), [Service accounts](../user/api.md#service-accounts) | none (gap 1) |
| Server self-update and rollback | [Update the server from the web UI](../user/updates.md#update-the-server-from-the-web-ui) | ![Updates page](../images/screenshots/admin-updates.png) |
| Docker install | [Start the server](../user/install-server-docker.md#start-the-server) | none (command-line install) |
| Linux install (tarball, deb, rpm) | [Install](../user/install-server-linux.md#install) | none (command-line install) |
| Windows install (zip, setup program) | [Install](../user/install-server-windows.md#install) | none (command-line install) |
| Download and check a release | [Check on Linux](../user/download-and-verify.md#check-on-linux), [Check on Windows](../user/download-and-verify.md#check-on-windows) | none (command-line install) |
| Gameweaver backup and recovery | [Back up on Linux](../user/backup-and-recovery.md#back-up-on-linux), [Move to a new machine](../user/backup-and-recovery.md#move-to-a-new-machine) | none (command-line) |
| PostgreSQL version change | [Move with Docker](../user/upgrade-postgresql.md#move-with-docker), [Move your own PostgreSQL](../user/upgrade-postgresql.md#move-your-own-postgresql) | none (command-line) |
| Woven install from a release | [Install from a release](../user/install-woven.md#install-from-a-release) | none (command-line install) |
| Reverse proxy | [Requirements for every proxy](../user/reverse-proxy.md#requirements-for-every-proxy) | none (configuration files) |

## Gaps

| Gap | What is missing | Next step |
| --- | --- | --- |
| 1 | Screenshots for the features marked `none`: the generator in `web/e2e/docs-screenshots.spec.ts` covers the main screens only ([gallery](../screenshots.md)) | Add the screens to the generator and the gallery, then link them from the guides |
| 2 | No screen of the web app links to the user guide: `EmptyState` supports `docsHref`, but no page passes it, and the proxy hint in the admin settings banners names `docs/user/reverse-proxy.md` in plain text | Pass `docsHref` from the empty states of the list pages once the docs are published at a stable address; the link check already validates any `docs/...` page named in `web/src` |
| 3 | The Minecraft walkthrough in [first-game-server](../user/first-game-server.md#walkthrough-a-minecraft-java-server) has not been followed from scratch by a reviewer | A human runs the walkthrough on a clean install and notes the result in the merge request |
