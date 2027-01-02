# Accessibility (WCAG 2.2 AA)

The web app targets WCAG 2.2 level AA. Automated axe checks cover every route in every built-in theme; the keyboard pass is automated where a browser can do it; the screen reader pass is manual.

## Automated checks

`web/e2e/a11y.spec.ts` runs `@axe-core/playwright` with the tags `wcag2a`, `wcag2aa`, `wcag21a`, `wcag21aa` and `wcag22aa` and fails on serious or critical violations. Moderate and minor findings are attached to the test report as annotations.

- Routes: `web/e2e/fixtures/a11y-routes.ts` lists the setup page, the public pages (login, password reset, registration, invitation, email verification, MFA, not found) and every signed-in page. Add every new route there.
- Themes: Dark, Darker, Hackerman and Bright. Public pages read the theme from `localStorage` (`gw.theme`); signed-in pages read it from the account preferences, which the spec sets through `PATCH /api/v1/me/preferences`.
- Data: the spec runs on the mocked World, no `gw-server` needed. `web/e2e/fixtures/showcase.ts` puts something on every page; a new page that reads new endpoints gets their answers there.
- Run: `pnpm exec playwright test --project=a11y` in `web/` (add `--grep` to narrow it); `pnpm test:e2e` includes it. The pipeline job `test:web-ui` runs it with the [visual baselines](testing.md#visual-baselines), and `just test-ui` does the same locally.

Gamer Mode is off in these runs, except that the dashboard is also scanned with it on in Dark and Bright. `e2e/style.spec.ts` checks the contrast of rainbow text in every theme, which axe cannot judge, and that forced colors leave no transparent text. Axe cannot measure text over the animated background, which dark schemes draw at full strength, so no text sits on it directly: every block of text is on an opaque surface ([page layout](web.md#page-layout)), and contrast is judged from the surface tokens.

## Contrast token changes

Brand colors changed to reach 4.5:1 for text on badges, outlined buttons and tinted surfaces. The owner reviews these because the palette is part of the brand. Values are `--mud-palette-*` in `web/src/styles/themes.css`.

| Theme | Token | Before | After | Measured failure |
| --- | --- | --- | --- | --- |
| Dark, Darker | success | `#007e33` | `#4ccf7f` | 2.17 to 2.71 on badges |
| Dark, Darker | info | `#3299ff` | `#4aa5ff` | 4.39 on the info badge |
| Dark, Darker | error | `#f64e62` | `#ff7284` | 3.68 on outlined buttons, 3.97 on badges |
| Dark, Darker | primary | `#bb86fc` | `#cfa5ff` | 3.76 on the primary badge |
| Dark, Darker | text-secondary | `rgba(255,255,255,0.55)` (Darker `0.5`) | `rgba(255,255,255,0.65)` | 4.24 on the neutral badge |
| Hackerman | secondary and text-secondary | `#c933c9` | `#d440d4` | 4.34 on the neutral badge, 4.37 under filled buttons |
| Bright | primary | `#1a75c5` | `#1565ae` | 3.80 on the primary badge |
| Bright | info | `#2674c2` | `#1d66b0` | 4.02 on the info badge |
| Bright | success | `#007e33` | `#007430` | 4.11 to 4.27 on badges |
| Bright | warning | `#9d6700` | `#8a5a00` | 3.83 to 4.00 on badges |
| Bright | error | `#c73f4f` | `#b8303f` | 4.04 on the error badge |

The matching `-rgb` tokens changed with them. Custom themes keep the colors the user picked.

## Fixes in feature files

- `AppBar` account button: the accessible name was an `aria-label` that did not contain the visible initials (WCAG 2.5.3). The name now comes from visually hidden text and the initials are `aria-hidden` (`UserAvatar`).
- Jobs page and server schedules: `Run now` buttons are labeled `Run now for <name>` so the label contains the visible text.
- Metrics range selector: the visible `5m` is `aria-hidden` and a visually hidden `5 minutes` carries the name.
- Audit event table: the `Open` button label starts with `Open details of ...`.

## Keyboard pass

The `a11y: keyboard pass` describe in `a11y.spec.ts` runs on the mocked World in the Dark theme unless noted. Results from the last run are in the table; rows that need a real host or a second factor are covered by component tests only.

| Flow | How it is checked | Result |
| --- | --- | --- |
| Login | Tab order skip link, username, password; Enter submits | pass |
| Dialog (Add host) | Enter opens, 15 Tabs stay inside the dialog, Escape closes, focus returns to the trigger | pass |
| Data table sort | Enter on the Name sort button changes `aria-sort` | pass |
| Server detail tabs | ArrowRight moves and selects the next tab, Home returns to the first | pass |
| Create wizard | Tab walks the page's controls and leaves it without a trap | pass |
| Mobile navigation | Enter opens the navigation dialog, focus is inside, Escape closes and focus returns to the button | pass |
| Touch targets | At 390px wide every header button and link is at least 44px | pass |
| Focus visibility | The first six tab stops on the servers page have a 2px outline in all four themes | pass |
| MFA prompt | needs a pending second factor; covered by the component tests in `web/src/features/auth` (`MfaChallenge.test.tsx`) | no keyboard pass |
| Console input, Escape leaves | needs a running game server with a console; covered by `web/src/features/console/Console.test.tsx` | no keyboard pass |
| Priority reorder buttons | covered by `web/src/features/profiles/PriorityReorder.test.tsx` (arrow keys and Move up and Move down buttons) | no keyboard pass |

Target size at 24px is part of the axe `target-size` rule in the automated run.

## Screen reader pass (NVDA + Firefox)

No automated test covers screen reader output. After a change to announcements or control names, check with NVDA and Firefox: job progress announcements, toasts, status badge text, the console `role=log`, dialogs, table sort, reorder buttons, the mobile navigation and the watch toggles.
