# Getting around

Audience: people who use the Gameweaver web interface.

## Layout

- The app bar at the top has the navigation button, the refresh button, the notification bell (with the unread count; see [notifications](notifications.md)) and your avatar. The avatar opens the settings panel.
- The navigation on the left starts as a narrow icon rail. Use the navigation button to widen it and show labels; Gameweaver remembers the choice in this browser.
- Breadcrumbs above the page show where you are and link back up.
- Entries you have no permission for do not appear. Admins see all of them.

| Entry | Opens | Shown to |
| --- | --- | --- |
| Dashboard | Status overview | Everyone |
| Admin | Settings, email and sign-in providers | `settings.manage` |
| Games | The [game catalogue](games.md) | `game.view` |
| Profiles | [Profiles](profiles.md) | `profile.view` |
| Hosts | [Hosts](hosts.md) | `host.view` |
| Servers | [Game servers](game-servers.md) | Everyone |

## Dashboard

The dashboard is the first page after sign-in. It answers whether anything is broken or needs action.

![Dashboard](../images/screenshots/dashboard.png)

- Status tiles count running, stopped, crashed and updating servers, online and offline hosts, running activities and activities that failed in the last 24 hours. They count only what you can see.
- Needs attention lists crashed servers, offline hosts, failed activities of the last 24 hours and hosts with a Woven update available. Each row has a status badge, the reason and an action: Restart for a crashed server, View for everything else.
- Favourites shows the servers you marked as favourites; Your servers shows the servers you own. Each card has the cover image, name, game and status, and Start, Stop or Restart buttons. A running server has a green animated border and a crashed one a red border.
- Your hosts shows each host with CPU and memory gauges. An offline host shows when it went offline and for how long.
- Cards update live. While the pointer or keyboard focus is inside a section, cards stay in place; they reorder when you leave it.
- With no hosts or servers yet, the page offers Add your first host and Create a server.

## Small screens

Under 768px wide the navigation button opens the navigation as a panel over the page. Press Esc or the close button to dismiss it. A bar at the bottom links to the main pages.

![Dashboard on a phone](../images/screenshots/dashboard-mobile.png)

## Settings panel

Open it from your avatar. It shows your account, the theme buttons, the Gamer Mode switch, the motion setting, your time zone (the one you chose in your [display options](accounts.md#display-options)) and when the session ends, and the Log out button. See [themes](themes.md) for the choices.

## Keyboard and screen readers

- The first Tab stop on every page is "Skip to main content".
- After you open another page, focus moves to its heading and the browser title changes to the page name followed by Gameweaver.

## Signed out or lost

- Opening a page while signed out takes you to the sign-in page; after signing in you return to the page you asked for.
- An unknown address shows "Page not found" with a link to the dashboard.
- If a page part cannot be loaded after Gameweaver was updated, the page reloads once. If it fails again, an error with a Retry button appears; reload the browser tab to fetch the new version.

## Searching, filtering and sorting lists

- Search, filters, sort order and page are kept in the address, for example `?q=conan&sort=name&page=2`. Copy the address to share a filtered view; whoever opens it sees the same list, within what their permissions allow.
- The search box applies after a short pause in typing. Choosing a filter, a sort column or another page adds a browser history entry, so Back returns to the previous view.
- A value that is not valid, such as `page=abc`, is ignored and the default is used.
- Click a column heading to sort; click it again to reverse the order. Under 768px the table becomes a list of cards.
- Use the density buttons above a table to switch between compact and comfortable rows.
- While the pointer is over the table (or focus is inside it), live updates do not move rows. A button such as "3 updated - show" appears; press it to apply them.
- When nothing matches, "No results" offers Clear filters.
