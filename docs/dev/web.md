# Web app

React SPA in `web/`, built with Vite and served by the Rust backend in production.

## Toolchain

- Node 26.15.0 (`.node-version`), pnpm 12.29.0 (`packageManager`)
- React 19.3.1 with the React Compiler (`babel-plugin-react-compiler` 1.0.0 through `@rolldown/plugin-babel` 0.3.2 and `reactCompilerPreset` from `@vitejs/plugin-react` 6.3.1)
- Vite 8.4.4, TypeScript 6.0.3, Vitest 5.1.2 (jsdom), Testing Library, msw 3.0.11, Playwright 1.66.0 (`test:e2e`)
- Biome 2.6.11 for format and general lint; ESLint 10.17.0 with typescript-eslint 8.76.0 runs only `react-hooks` and `jsx-a11y` rules on `src`
- All versions are exact pins (no `^` or `~`)

## Scripts

`dev`, `build` (`tsc -b && vite build`), `typecheck`, `lint` (`biome check . && eslint src`), `format`, `test`, `test:e2e`. The dev server proxies `/api` and `/api/ws` to `http://127.0.0.1:7080`.

## TSDoc convention

Every exported function, component, hook, type and constant of `web/src` carries a `/** ... */` comment. No tool enforces it (Biome and ESLint do not check for it), so reviewers check it.

- The first sentence says what the symbol is for, or the contract a caller relies on; do not restate the name or describe the implementation
- A component documents each prop on the property of its props interface, as `NavItem` does in `app/nav.ts`; a function adds `@param` or `@returns` only when the name and the type do not carry the meaning
- Document what the type system cannot say: the unit of a number, which verb a permission string is, what a rejected promise means, who owns a returned subscription
- Comments never mention plans, tickets or sessions: [conventions.md](conventions.md#comments)

## Why TypeScript 6

The peer ranges of two tools exclude TypeScript 7: typescript-eslint declares `>=4.8.4 <6.1.0` (8.76.0 as pinned, and the latest 8.79.0) and openapi-typescript 7.13.0 declares `^5.x`. TypeScript stays on 6.0.x until both accept 7. `pnpm why typescript` must show only 6.0.x.

## Peer override

eslint-plugin-jsx-a11y 6.10.2 declares `eslint ^9` only. `overrides` with `eslint-plugin-jsx-a11y>eslint:peer` widens it to include ESLint 10; the plugin's rules run correctly under ESLint 10 (lint passes). Remove the override once the plugin declares ESLint 10 support.

## pnpm supply-chain settings

Configured in `web/pnpm-workspace.yaml` (pnpm 11+ names; `.npmrc` only carries registry and auth settings):

- `minimumReleaseAge: 4320` (minutes, 3 days); there are no `minimumReleaseAgeExclude` entries ([dependencies.md](dependencies.md#web-webpnpm-workspaceyaml) says when a temporary one is allowed)
- `strictDepBuilds: true` and an empty `allowBuilds` map: dependency lifecycle scripts do not run, and an unreviewed build script fails the install; add `package: true` entries to allow one
- `blockExoticSubdeps: true`: transitive git or tarball dependencies are rejected
- `trustPolicy: no-downgrade`: install fails if a package's trust level dropped
- Frozen lockfile: pnpm defaults `frozenLockfile` to true in CI when a lockfile exists; CI should still run `pnpm install --frozen-lockfile` explicitly

`onlyBuiltDependencies` was removed in pnpm 11 in favor of `allowBuilds`. `VITE_` variables are public and must never carry secrets.

## Pinned below latest

- `@babel/core` 7.29.21, `@babel/runtime` and `@babel/plugin-transform-runtime` 7.29.20: the newest 7.29 releases, held on 7 although 8 exists; the plugin's peer range is `^7.29.0 || ^8.0.0-rc.1`
- `typescript` is held at 6.0.3 although 7.1.2 exists (see above)

## Styling

Plain CSS with custom properties; no Tailwind and no runtime CSS-in-JS. `web/src/styles/index.css` is the single global entry (imported in `main.tsx`) and pulls the files in layer order.

### Layers

`layers.css` fixes the cascade order: `tokens, themes, base, background, animations, effects, components, reduced-motion`. Every global rule lives inside its layer, so a later layer wins without specificity tricks. Component CSS Modules must wrap their rules in `@layer components`; unlayered CSS beats every layer and breaks theming and reduced motion. The first stylesheet naming the layers fixes their order, so `main.tsx` imports `index.css` before anything else (`components/layerOrder.test.ts`). `@property` rules sit outside layers because they are global registrations.

### Tokens and themes

- `tokens.css` defines the Dark palette on `:root` as `--mud-palette-*` (the names the ported effect CSS reads, plus `-rgb` triplets for accents) and the `--gw-*` tokens below. New code uses the `--gw-*` names. Tokens that follow the theme are declared on `:root, [data-theme]`, so a nested element with its own `data-theme` re-resolves them.
- `themes.css` has one `[data-theme="..."]` block per theme: `dark`, `darker`, `hackerman`, `bright`, `custom-1`, `custom-2`, `custom-3`. Accent values come from the original app; unspecified tokens use the MudBlazor 8.11 palette defaults. `--mud-palette-border-opacity` (0.5) is a chosen value.
- Custom themes carry default colors in `themes.css` and are overridden at runtime by `CustomThemeStyle` in `features/theme/themes.ts`, which validates each value as `#RRGGBB` and writes it, with the values derived from it, through `style.setProperty`. No `<style>` element and no `style` attribute is used, so the app's own styles need no `unsafe-inline`; only the library-injected `<style>` elements described under "CSP smoke result" need `style-src-elem 'unsafe-inline'`.
- `ThemeProvider` writes `data-theme`, `data-scheme` (`dark` or `light`; a custom theme with colors takes it from its surface color, so CSS that depends on the scheme selects this and not a theme id), `data-gamer`, `data-motion` (`system`, `reduced`, `full`) and `data-hidden` on `<html>`. Choices persist in `localStorage` (`gw.theme`, `gw.gamer`, `gw.motion`) until the user preferences API replaces the store.
- `base.css` holds the element rules in the `base` layer, so any component class wins: link color (`--gw-link`), one `h1` size, a borderless `fieldset`, `accent-color` for native controls and the focus outline.

| Token | Use |
| --- | --- |
| `--gw-surface-canvas`, `--gw-surface-1`, `--gw-surface-2`, `--gw-surface-overlay` | Page; sections, cards and tables; header rows and insets; dialogs, menus and toasts |
| `--gw-surface-sunken`, `--gw-surface-code` | Input fill; code blocks |
| `--gw-text`, `--gw-text-muted`, `--gw-link` | Body text, secondary text, links |
| `--gw-color-primary` and the other accents | The palette accents |
| `--gw-border-subtle`, `--gw-border`, `--gw-border-control` | Dividers, containers, inputs (3:1) |
| `--gw-scrim`, `--gw-scrim-media`, `--gw-on-media` | Modal backdrop; backdrop and text over images |
| `--gw-elevation-raised`, `--gw-elevation-hover`, `--gw-elevation-overlay` | Shadows. The numbered `--gw-elevation-N` shadows remain for existing components |
| `--gw-state-hover`, `--gw-state-selected`, `--gw-disabled-opacity`, `--gw-focus-ring` | Interaction states; the focus ring is an `outline` shorthand |
| `--gw-text-xs` to `--gw-text-2xl`, `--gw-font-sans`, `--gw-font-mono` | Type |
| `--gw-space-N`, `--gw-radius-sm`, `--gw-radius`, `--gw-radius-lg`, `--gw-radius-pill` | 4px spacing scale; radii of 4, 6 and 8px, and the pill |
| `--gw-icon-lg`, `--gw-icon-xl` | Large decorative icons |
| `--gw-shade`, `--gw-shimmer` | Hover darkening of a filled control; the loading wave of `Skeleton` |
| `--gw-content-wide`, `--gw-content-form` | Content column widths |

`--gw-ink` (black on light themes, white on dark ones) only feeds other tokens.

Raw colors, shadows, radii, font sizes and spacing belong in `web/src/styles/`. `scripts/ci/check-styles.sh` (run by `check-web.sh`) fails on a literal anywhere else in `web/src`, test files apart; percentage radii and `0` pass. `gap`, `padding` and `margin` use the `--gw-space-*` scale so that the compact density applies; `1px`, `2px` and `-1px` pass. The script names the few files that hold color data, SVG viewBox units or the fixed room of a control, with the reason.

### Custom theme derivation

The account stores a name and 11 colors per custom theme. `CustomThemeStyle` derives the rest in the browser:

- The scheme (`color-scheme`, shadows, scrim) is light when black reads better on the surface color than white, else dark
- Text is the primary color and muted text the secondary color when they reach 4.5:1 on every surface; otherwise black or white, and a mix of it for muted text
- Title and navigation bar text is checked against its own bar in the same way
- Surfaces 2 and overlay are tints of the surface color; borders are mixes of it with black or white, and input borders are strengthened until they reach 3:1
- A page background too far from the surface color to share a text color is left out of these checks
- The `custom-1` to `custom-3` blocks in `themes.css` hold the derived values of their default colors

### Bright theme contrast changes

Bright is a real light theme (white surface, `#f4f5f7` background). The original light theme reused the dark palette slot with a `#616161` surface. These values were darkened because the original accents fail WCAG AA (4.5:1) as text on the light surfaces; a unit test (`themes.test.ts`) keeps them passing, and checks text, muted text, links and input borders on every surface of every theme.

| Token | Original or default | Bright |
| --- | --- | --- |
| primary | `#1E88E5` (3.5:1) | `#1565ae` (also the app bar) |
| secondary | `#ff4081` | `#c22f61` |
| tertiary | `#1ec8a5` | `#137f68` |
| info | `#3299ff` | `#1d66b0` |
| warning | `#ffa800` | `#8a5a00` |
| error | `#f64e62` | `#b8303f` |
| surface | `#616161` | `#ffffff` |

Hackerman keeps its green and purple with two values changed for contrast:

| Token | Original | Now |
| --- | --- | --- |
| secondary text and secondary | `#800080` (2.2:1 on black) | `#d440d4` |
| success | `#800080` (purple) | `#00d000` (green, 10:1) |

Dark and Darker use their own opaque surface, text and border colors, with cards lighter than the page.

### Effects

- `background.css`: the fixed dot-matrix background (`.background-perlin-noise`, rendered by `ThemeBackground`: `aria-hidden`, `pointer-events: none`, behind content). The mask image is `public/images/perlin-noise-mask.png`. Dark schemes draw it at full strength with near-white gradient ends; light schemes use the muted text color and opacity 0.6. The field is sized by the window (`100vw` by `100lvh`) with its mask placed from the top left, and `base.css` reserves the scrollbar gutter (`scrollbar-gutter: stable`, and no second margin from the dialog scroll lock), so neither the dots nor the page column move when a scrollbar or a dialog appears. `e2e/style.spec.ts` checks this with scrollbars shown.
- `animations.css`: alert pulses and glows, status borders, and the Gamer Mode rainbow effects (in the `components` layer, see below).
- `effects.css`: hover elevation for interactive cards (`.game-card-lift`).
- `reduced-motion.css`: disables animations and transitions when the OS asks for reduced motion (unless `data-motion="full"`) or `data-motion="reduced"`, and pauses animations while `data-hidden` is set.

Gamer Mode effects only apply under `:root[data-gamer]`, and not under `forced-colors`, so no text turns transparent. Shared parts carry the classes all the time, so pages never ask for the mode. The rules sit in `@layer components`: module styles would beat them in the `animations` layer.

| Class | Effect | Carried by |
| --- | --- | --- |
| `.rainbow-text` | Gradient text, each hue mixed with `--gw-ink` (with the app bar text color in the bar). Put it on an inline element around the text | App name, section titles, titles of running or `active` cards, names of active `DataTable` rows |
| `.rainbow-label` | Wrapper that does the same to the `label` inside it | The Gamer Mode switch |
| `.border-rainbow` | Ring that follows the border radius; moves only on hover or focus | `StatTile`, section headers, game cards |
| `.border-rainbow-glow` | Ring and blurred halo when the element has `data-running` (or on hover) | `EntityCard` with `alertState="running"` or `active` (an online host), active `DataTable` rows shown as cards |
| `tr[data-active]` | Ring and glow drawn cell by cell, with a gradient fixed to the window so the parts join; a ring on the row itself differs between browsers | `DataTable` rows for which `isActive` is true |

Looping motion is limited to the app name, the switch label, running cards and active rows. `DataTable` sets `data-onscreen` on the active rows in view, and only those move. Running cards get `content-visibility: auto`, so those outside the window are not rendered; `overflow-clip-margin` keeps the halo from being clipped. Crashed, warning and offline cards keep their status border, and status badges never change.

Blurred halos (`.border-status-default`) render on hover; `.border-status-success` and `.border-status-error` always animate.

### Add an effect

1. Put the keyframes and class in the matching layer file, reading colors from `--mud-palette-*` or `--gw-*` so every theme recolors it.
2. Animate `transform`, `opacity` or registered custom properties; avoid layout properties.
3. If it loops forever, make sure the `reduced-motion.css` selectors cover it (they cover every element and pseudo-element) and keep blur-heavy pseudo-elements to hover or status states.
4. Add a sample to `features/theme/StylePreview.tsx`.

### Style preview

In development only, `/__style` shows the background, every effect, each theme and the theme, Gamer Mode and motion controls. `pnpm test:e2e` checks that no infinite animation runs under reduced motion (`getAnimations()`) and that no CSP violation or `style` attribute appears. First run needs `pnpm exec playwright install chromium`. A change to tokens, shared components or page layout also changes the screenshot baselines; see [testing.md](testing.md#visual-baselines).

### Fonts and assets

Roboto 300, 400, 500 and 700 (latin subset, from `@fontsource/roboto` 5.3.1, OFL) are copied to `src/assets/fonts/` and declared in `styles/fonts.css`, so no third-party host is contacted. Default cover images are in `public/`.

### Brand assets

The icon set is the transparent variant (thin outline, readable on every theme). Masters live in `assets/brand/` (`gameweaver-transparent.svg`, `gameweaver-transparent.ico` for the Windows setups; see its README). The web app has its own copies in `web/`: `public/` holds `favicon.ico`, `favicon.svg` (black rounded square), `apple-touch-icon.png`, `icon-192.png`, `icon-512.png`, the two `icon-maskable-*` files and `site.webmanifest`; `index.html` links them. `src/assets/brand/gameweaver-small.svg` is the variant redrawn for 32 px and below, rendered by `components/brand` `BrandMark` in the app bar and on the sign-in pages (decorative next to the visible name, otherwise named "Gameweaver"). The server serves `.webmanifest` as `application/manifest+json` and the CSP carries `manifest-src 'self'` because `default-src 'none'` would otherwise block the manifest. To refresh the icons, take the new set from the design owner, inspect each file you copy (no scripts, event handlers, external references, `<foreignObject>` or editor metadata in SVG; `file` must agree with each extension), replace the files above and update `site.webmanifest` colors if the theme tokens change. The documentation screenshots show the logo and are regenerated with `just screenshots`.

## Component kit

Shared components live in `web/src/components/`. Import from the barrels (`@/components/layout`, `@/components/data`, `@/components/ui`, `@/components/status`, `@/components/safe`). Each component has a `.module.css` wrapped in `@layer components`, and a test that uses role queries plus an axe check (`src/test/axe.ts`; color contrast is left to the browser because jsdom has no layout). `KitGallery.tsx` shows every component on `/__style`; add a sample there with each new one.

### Page layout

- Order inside the content column: banners, `PageHeader` (with breadcrumbs when there are two or more), `SectionNav`, filters, content
- The shell owns the gutters (16px, 12px below 768px), the column capped at `--gw-content-wide`, the banners and the 16px between them and the page. `PageLayout` owns the page's own width and the 24px between its blocks. Pages add no outer padding, margin or `max-width`
- `useBreadcrumbs()` from `features/shell` returns the trail for `PageHeader breadcrumbs` (nothing for fewer than two crumbs); the shell shows the trail itself on pages that do not call it
- Only the canvas shows the dot background. Every block of text, form, table, list and empty state sits on an opaque surface: `Section` when it has a title, `Card` when it has none
- Page titles are left aligned with the actions at the end; section titles are centered in their header. Labels are in sentence case
- One `filled` button per page for the primary action; `intent="neutral"` for everyday actions, `error` only for destructive ones

| Component | Use |
| --- | --- |
| `PageLayout` | Centered content column, `width="wide"` or `"form"`, 24px between blocks |
| `PageHeader` | The `h1` with `meta`, `actions`, `breadcrumbs` and `description` |
| `SectionNav` | Links between the pages of one area; `wrap` for a long list instead of sideways scrolling |
| `Section` | Titled surface with `actions`, `tone`, `flush` (tables and lists edge to edge) and `footer` |
| `ActionBar` | Save and discard row, `sticky` for long forms; draws no box of its own inside a `Section` or `Dialog` unless sticky |
| `Stack` | Column or wrapping row with a standard gap |
| `RowList`, `RowListItem` | [Rows that line up](#rows-that-line-up): status, text and actions in shared columns |
| `DataTable`, `ListToolbar`, `Pagination` | [List pages](#list-pages) |
| `SimpleTable` | Short table without sorting or paging; cards below 768px; a `nowrap` column keeps short values and row actions on one line |
| `KeyValueList` | Label and value facts |
| `CardGrid` with `StatTile` or `EntityCard` | Figures and entity cards as a list; `columns={4}` for an even tile grid |

### Rows that line up

`layout/RowList` shows rows of status, text and actions (dashboard issues, server activity, update steps). The rows are subgrids of the list, so the status column is as wide as the widest status and the text of every row starts at one position, whatever the label, text size or density. On a narrow list the actions go below the text. `ordered` makes an `ol`, `framed` draws the border of a list that stands on its own. Do not build such rows as one flex row each: the text then starts where each status ends.

### Page filter and collapsible sections

Settings, admin, profile and configuration pages have a filter bar at the top. The shared parts are in `components/filter/`; `/__style` has a sample.

```tsx
const filter = usePageFilter();
const sections = useSectionState("admin-email"); // leave out on a page with one section

<PageFilterScope filter={filter} sections={sections}>
	<PageFilterBar filter={filter} sections={sections} />
	<CollapsibleSection id="email-smtp" title="SMTP settings">
		<FilterItem terms={["SMTP server", "smtp.host", host]} changed={host !== saved} error={Boolean(hostError)}>
			<TextField label="SMTP server" value={host} error={hostError} />
		</FilterItem>
	</CollapsibleSection>
</PageFilterScope>
```

- A field is found when every typed word occurs in its `terms` or its section title, without regard to case. Name in `terms` what the field shows: name, key, description, value, chosen option, on or off, and why it is read only. Never pass the value of a sensitive setting, password or token, drafts included
- The typed text stays in component state. Never put it in the address, storage, a log or a request
- Fields and sections are hidden with `hidden`, never unmounted. An element with its own `display` needs a `[hidden]` rule
- `CollapsibleSection` is a `Section` with the title as a button. `searchContent` finds a section of facts by the text it shows, `terms` adds text such as setting keys, `error` opens it for a failure that belongs to no field, `pinned` and `pinWhileChanged` keep it open; `pinned` is for a warning or a running operation, and the section stays open after it until closed. A link to `#<id>` opens it
- Sections are closed at first; what was opened stays open for the browser session (`sessionStorage` key `gw.sections.<page>`). While something is typed, sections with matches are open and the others are hidden
- A field the filter has shown stays shown, and counted if it matched, until the typed text changes, so editing or switching it does not make it leave
- `changed` and `error` on a `FilterItem` give its section the badges and open it; the first refused field takes the focus, once per error. `useHiddenChanges` gives the save bar the number of changed fields out of sight
- Outside a `PageFilterScope` the section is a plain `Section` and the item adds nothing, so shared forms can use both
- List pages use the search box of `ListToolbar` instead; `filterTerms` and `matchesFilter` apply the same rule to rows that are already loaded
- The accessibility run scans a page with "Expand all" a second time, and tests that look for a field by role open the sections first

### Controls

- `ui/` actions: Button (`outlined` default, `filled` or `text`; intents primary, secondary, tertiary, success, warning, error, info, neutral; `pending` disables and shows a spinner; `asChild` styles a link), IconButton (requires `label`), CopyButton, SegmentedControl
- Forms: Field, TextField, PasswordField (visibility toggle, 24 character `crypto.getRandomValues` generator, `autocomplete` set for password managers), TextArea, FileInput, Select (Radix; `showLabel` in forms), Combobox (own ARIA 1.2 implementation, no Radix primitive exists), Switch (`hideLabel` where a column header names it), Checkbox, CheckboxGroup, RadioGroup, FormRow
- Feedback and display: Alert, Dialog, AlertDialog (focus starts on Cancel), ConfirmDestructive (names the target, optional type-to-confirm, verb-labeled danger button; rejecting `onConfirm` keeps it open), Tooltip, Toaster and `useToast`, Skeleton, EmptyState, ErrorState, Spinner, ProgressBar, Badge, Card, Text, CodeBlock, Tabs
- `Dialog size="lg"` gives wide content such as commands to copy more room
- `intent="neutral"` also covers Cancel, Close and Watch
- Accent colors used as text are mixed with `--gw-ink`, so a light custom accent stays readable
- Tables, empty states and toolbars draw their own frame; inside a `Section`, `Card` or dialog the `--gw-frame-*` properties remove it
- Toasts: errors persist until dismissed, other tones close after 6 s; Radix pauses the timer on hover and focus
- Targets are at least 24px and 44px on coarse pointers; the global `:focus-visible` outline lives in `base.css`
- `status/StatusBadge` is the single status vocabulary: icon, text label and tone for every `ServerStatus` and `HostStatus` (`status.ts`). Failing states reuse the `border-pulse-*` effect classes. An unknown value renders as "Unknown"; extend the lists in `status.ts` when the runtime adds states
- `safe/SafeRichText` is the only component that renders HTML. It converts markdown with marked, sanitizes with DOMPurify against a named profile (`banner` or `store-description`), keeps only `https:` and `mailto:` links and forces `target="_blank"` with `rel="noopener noreferrer"`. Biome's `noDangerouslySetInnerHtml` is an error everywhere else; the one override is in `biome.json`
- Icons come from `react-icons/md` (Material, tree-shaken per icon)
- Radix packages are pinned to the newest versions older than `minimumReleaseAge`; a broad Radix release on 2026-12-17 means 1.3.4 for dialog and similar older patch versions for the rest

### CSP smoke result

`e2e/csp-smoke.spec.ts` serves a built page (`e2e/csp/`) with the server's policy (`e2e/csp/policy.ts`, which mirrors `content_security_policy` in `crates/gw-server/src/http/headers.rs`) and exercises Dialog, Popover, Tooltip, Select and an xterm.js terminal. Under a plain `style-src 'self'` these inject inline `<style>` elements, which the browser blocks:

| Source | Injected style | Nonce support |
| --- | --- | --- |
| `react-remove-scroll-bar` (Radix Dialog, AlertDialog, Select, Popover when modal) | `.with-scroll-bars-hidden` and the body scroll lock rule | global `__webpack_nonce__` |
| Radix Select viewport | `[data-radix-select-viewport]` scrollbar hiding | `nonce` prop |
| xterm.js 6.0.0 DOM renderer and scrollbars | `.xterm-dom-renderer-owner-N` rules, scrollable element styles, glyph dimension styles | none |

Inline `style` attributes are not an issue: React and Radix set styles through the CSSOM, which CSP allows.

xterm.js has no nonce hook, so a per-response nonce does not fix it. The server CSP therefore keeps `style-src 'self'` and adds `style-src-elem 'self' 'unsafe-inline'` and `style-src-attr 'none'` (applied in `headers.rs`). Risk: injected markup could add `<style>` rules, but `default-src 'none'` with `img-src` limited to `'self'`, `data:` and the allowed image hosts, and `font-src 'self'` stops CSS from requesting anything off-site, and scripts and inline style attributes stay blocked. The spec asserts zero violations from the components under this policy and that an inline `style` attribute is still refused. The alternative is patching xterm.js to take a nonce, at the cost of maintaining a patch.

## Routing and shell

- TanStack Router 1.171.0 file routes under `src/routes/`, with `@tanstack/router-plugin` 1.170.1 (`autoCodeSplitting: true`) in `vite.config.ts`. The plugin writes `src/routeTree.gen.ts` on `vite dev` and `vite build`; the file is committed (`tsc` needs it) and excluded from Biome and ESLint. Zustand 5.1.0 holds shell UI state (`features/shell/uiStore.ts`; only the desktop nav state persists, under `gw.shell`).
- `_authed.tsx` is the guard layout: `beforeLoad` loads `GET /api/v1/session` (cached 30 s in `SessionClient`) and redirects to `/login?return_to=<path>`. `cleanReturnTo` accepts only same-origin relative paths (it mirrors the server's `clean_return_to`); use it wherever a `return_to` is read or written. `_authed/$.tsx` is the catch-all, so unknown paths ask for sign-in first and 404 inside the shell.
- `staticData.crumb` (a string or a function of the match) gives each route its breadcrumb and page title (`<page> - Gameweaver`). After a navigation `useRouteFocus` focuses the `<h1>` inside `<main id="main-content">`, or `<main>` itself. Pages that render outside the shell wrap content in `Main`.
- The desktop navigation rail is sticky under the app bar, one viewport tall, and scrolls on its own when the entries do not fit
- Opening or closing the rail transitions its width (225 ms). Labels are always rendered at the open width and the rail clips them, so icons stay put; closed labels become invisible once the transition ends, and the link takes its name from `aria-label`. Nothing transitions on first load or when the window crosses 768px, because the rail is mounted in its final state
- `app/nav.ts` is append-only: add `{id, label, icon, to, verb, bottom?}`. `verb` is a global verb (`null` for everyone); admins see every entry. `bottom: true` puts the entry in the bottom bar under 768px.
- `RouteErrorBoundary` is the default error component. A chunk load failure reloads the page once per build id (`sessionStorage` key `gw.chunk-reload.<build id>`, `ChunkReloadGuard`); the second failure shows `ErrorState`. `app/buildId.ts` reads `VITE_GW_BUILD_ID` and falls back to `dev` until the build id is baked in.
- `/__style` is `routes/[_]_style.tsx` (the `[_]` escape keeps the leading underscores from making it a pathless layout). In production the route only throws not-found and the preview import is removed from the bundle.
- `routes/login.tsx` and `routes/setup.tsx` render the pages from `features/auth/`. Drawers (`Drawer.tsx`) wrap Radix Dialog, slide in and out with CSS keyframes (Radix keeps a closing one until its animation ends) and return focus to the opener on close, unless the page has already moved it elsewhere.
- Playwright: `e2e/shell.spec.ts` mocks `/api/v1/session` and covers the skip link, title and focus, nav persistence, the 375px overlay, 320px overflow, the sign-in redirect, the rail animation, the settings and navigation drawers and the chunk-reload guard.

## Data and realtime

TanStack Query 5.108.7 and openapi-fetch 0.17.0 (5.108.8 and 5.108.9 are inside the release-age window).

### REST client

- `lib/api/client.ts` exports `api` (`createClient<paths>` over the generated schema) and `unwrap(result)`, which returns `data` or throws `ApiError`. Query functions are `async () => unwrap(await api.GET(...))`. The client sends `credentials: "same-origin"`; features never call `fetch`.
- `ApiTransport` is the `fetch` behind `api`. It sets a fresh `x-request-id` on every request and `X-GW-CSRF: 1` on mutating methods, and it reads `globalThis.fetch` per call so tests can stub it.
- Global rules, bound to the router and toaster by `features/shell/ApiBindings`:
  - 401: invalidates the session query and goes to `/login?return_to=<path>`. Requests to `/api/v1/session` and `/api/v1/auth/*` are exempt so sign-in errors stay on the form.
  - 403 `mfa_stepup_required`: opens `MfaStepUpDialog` (`POST /api/v1/auth/mfa`), then retries the original request once; a second failure is returned as is. Concurrent requests share one prompt.
  - 403 `mfa_required` and `mfa_enrollment_required`: redirect to `MFA_CHALLENGE_PATH` and `MFA_ENROLL_PATH` (`features/shell/authPaths.ts`) with `return_to`.
- `ApiError` carries `status`, `code`, `message` and `requestId`. Render `message` as text only. Failed mutations without their own `onError` toast the message with the request id and a copy button (`ToastOptions.copyText`); `ErrorState` takes `requestId` for queries.
- Stale tab: `BuildWatcher` compares `x-gw-build` with the baked build id and raises `NewVersionBanner` once (`role="status"`); it never reloads by itself. Development bundles (`dev`) skip the check.
- The build id is `GW_BUILD_ID` when set and valid, else the short commit hash, else the build time. `vite.config.ts` defines `import.meta.env.VITE_GW_BUILD_ID` with it and emits `build-id.txt` into `dist/` (token `[A-Za-z0-9._-]{1,64}`), which the server uses for `x-gw-build`.

### Query layer

- `lib/api/queryClient.ts`: `staleTime` 15 s; queries retry twice for network failures and never for server answers (any `ApiError`); mutations never retry. `SessionClient` loads the session through `fetchQuery` (30 s fresh).
- `lib/api/keys.ts` is append-only: add your factory to `queryKeys` and, for live data, one line to `topicQueries` mapping a topic family (the text before the first `:`) to the queries to refetch on `resync_required`.

### Realtime

- `lib/ws/manager.ts` holds the only socket (`/api/ws`, cookie auth, no token in the URL). `AppShell` starts it; topics subscribe through `useTopic(topic, onEvent, {onResync, onDenied})`, which batches events per animation frame and returns the connection state. `useConnectionState()` reads it alone. ESLint (`no-restricted-syntax`) allows `new WebSocket` only under `lib/ws/`.
- `onSubscribed` fires each time the server confirms a subscription. A page that loads over REST and then follows a topic reads again there, as `features/admin/jobs/useJobRun.ts` does for `job:{run_id}`: `JobLog` (`jobLog.ts`) merges REST and live lines by number, reads gaps with `/log?after=` and marks numbers the server left out; `runState.ts` keeps a late REST answer from undoing newer live state. The job list and job page follow `jobs`. Job routes: `admin/jobs_.$name.tsx` (`jobs.manage`) and `admin_.jobs.runs.$runId.tsx` (`jobs.manage` or `game.manage`, outside the admin layout).
- States: `connecting`, `live`, `reconnecting {attempt, nextAt}`, `refused {reason}` (close 4401 or 4403; no automatic retry), `offline {reason}` (browser offline, or paused after 5 minutes hidden). Each carries `lastSeenAt`.
- Backoff is full jitter: a random delay up to `min(30 s, 1 s * 2^(attempt-1))`; the attempt counter resets on open. Ping every 20 s. `retryNow()` skips the wait.
- Resume: the manager keeps `lastSeq` and `epoch` per topic and resubscribes with `since_seq` and `epoch`. Events at or below `lastSeq` are dropped. `resync_required` sets the position, invalidates the mapped queries and calls `onResync`. A topic the server denies is not resubscribed.
- `ConnectionBanner` (top of the content column, `role="status"`) is hidden while live. It shows a countdown with "Retry now", "Server unreachable" with the last update time after 3 failed attempts, "Sign in again" when refused, and the offline state. The countdown is `aria-hidden` so the region is not re-announced every second.

### Dates, density and uploads

- Dates and times go through `lib/format/dateTime.ts` (`formatDateTime`, `formatDate`, `formatTime`, `dateTimeFormat.custom`), never `toLocaleString()` directly, so the account's `timezone` preference applies everywhere. `AccountPreferencesSync` calls `applyDisplay` when the preferences load or change; it sets the zone and `data-density` on `<html>`. `styles/tokens.css` scales the `--gw-space-*` tokens under `:root[data-density="compact"]`. Pages already on screen pick a changed zone up at their next render.
- `ApiTransport.upload` (`lib/api/client.ts`) sends multipart forms over `XMLHttpRequest` for progress with the CSRF and request-id headers, and repeats the form once after a 401 re-authentication or a step-up, as `fetch` does. Build the form inside the callback so a retry gets a fresh body.
- `useConsoleStream` loads the REST snapshot (`/servers/{id}/console?step=`) for a non-primary launch step, as the live stream only follows the primary.
- The launch arguments of a discovery review use `ArgumentListEditor` (one argument per row, so an argument can contain spaces).

## Sign-in and setup pages

- `features/auth/`: `api.ts` (`AuthApi` and the error message mappers; later auth calls append sections there), `AuthPage` (centered card; children render below the heading, so provider buttons go between the heading and `LoginForm`), `LoginForm`, `SetupSteps` and `SetupAccountStep`, `passwordStrength.ts` (length only, mirrors the server policy of 12 to 128 characters).
- `/login` redirects a signed-in user to the validated `return_to` and sends an unset-up server to `/setup`. `/login?local=1` sends `local: true`, which the server needs while password sign-in is limited to that page. After sign-in the form goes to `MFA_CHALLENGE_PATH` when a second factor is outstanding, to `MFA_ENROLL_PATH` when enrollment is required, and otherwise to `return_to`. Failures show one generic message (never the server text); 429 and `sso_only` have their own text.
- `/setup` throws not-found once `GET /api/v1/setup` reports `required: false`. `SETUP_STEPS` in `SetupSteps.tsx` is the ordered step list; append a `{id, label, Component}` entry and the stepper shows once there is more than one. The final `onDone` goes to `/`. The setup token stays in component state only.
- Both pages render `AddressHint`, which asks `GET /api/v1/setup?origin=<location.origin>`. The answer holds only `origin_allowed` (the origin rule of `CsrfPolicy`) and `secure_cookie`; the configured `public_url` is never sent. The hint shows when the origin is refused, or the cookie is `Secure` and `window.isSecureContext` is false.
- The app must work on a page that is not a secure context (plain HTTP under a host name): use `randomUuid` from `lib/uuid.ts` (ESLint refuses `crypto.randomUUID` outside tests), and `CopyButton`, which falls back to a selected field when `navigator.clipboard` is missing.
- Smoke: `just e2e-smoke` (`scripts/ci/e2e-smoke.sh`) builds `web/dist` and a debug `gw-server`, starts it on `127.0.0.1:18080` with an empty data directory under `temp/e2e-smoke/`, runs `web/e2e/smoke-*.spec.ts` through `web/playwright.smoke.config.ts` and stops the server. The spec reads the token from `GW_SMOKE_DATA_DIR/setup-token`, creates the admin (generated password), logs out, checks a wrong password, signs in and checks `GET /api/v1/session`. `GW_SMOKE_SKIP_BUILD=1` reuses the builds, `GW_SMOKE_KEEP=1` keeps the run directory, `GW_SMOKE_HTTP_PORT` and `GW_SMOKE_WOVEN_PORT` change the ports. A second server on `18081` (Woven `17444`, `GW_SMOKE_NAMED_HTTP_PORT` and `GW_SMOKE_NAMED_WOVEN_PORT`) has `public_url = http://gameweaver.test:18081`; `smoke-plain-http.spec.ts` reaches it through `--host-resolver-rules`, so its page is not a secure context. The default Playwright config ignores `smoke-*` specs because they need the real server.

## List pages

`components/data/` is the shared list pattern; the server side is described under "List endpoints" in [api.md](api.md). `routes/[_]_list.tsx` (`/__list`, development only, `ListPreview.tsx`) is the reference page and the Playwright target (`e2e/list.spec.ts`).

- `listSearchSchema({sorts, defaultSort?, defaultDir?, filters?})` builds the zod schema for `q`, `sort`, `dir`, `page`, `per_page` plus feature filters (zod types by URL key, optional). Every field has a `.catch`, so an invalid value becomes its default and parsing never throws; `schema.parse({})` is the defaults. TanStack's JSON search parsing turns `?q=2024` into a number, so `q` accepts numbers; filter schemas must too if their values can look numeric.
- `useListSearch(schema)` returns `{search, text, setText, setFilter, toggleSort, setPage, setPerPage, clearFilters, filtered}`. `setText` debounces 300 ms and then replaces the history entry; the other setters push one and return to page 1. Pending text is committed together with the next explicit change. Values equal to the defaults are left out of the URL. It reads the router's current search, so use it on the route that owns the params.
- `toListQuery(search, filterKeys?)` gives the API query object (`q`, `sort`, `dir`, `page`, `per_page`, `filter[key]`); `listQueryKey(featureKey, search)` appends it to the feature's key from `keys.ts` so each view caches separately. Use `placeholderData: keepPreviousData` so paging keeps the old rows visible.
- `DataTable` takes column definitions, `rows`, `loading` (first load), `fetching`, `error`, `sort`/`onSort`, `filtered`/`onClearFilters`, an `empty` node and `viewKey` (the serialized search). It renders skeleton rows, `ErrorState`, the empty node, or "No results" with Clear filters. Sort headers are buttons with `aria-sort`. Below 768px it renders a card list (`primary` column is the card title). Sorting is server-side; there is no client-side sort.
- While the pointer is over the table or focus is inside it, incoming rows are held and an "N updated - show" pill applies them; a change of `viewKey` (the user sorted, filtered or paged) applies immediately.
- Density (compact, comfortable) persists in `localStorage` as `gw.table-density`; its switch sits over the end of the header row.
- `ListToolbar` is the search box plus filter chip groups (`aria-pressed`; pressing the active chip clears it). Other filter controls go in as children and view switches in `end`. Below 768px the filters collapse behind "Filters (n)". `Pagination` shows the range and previous and next, and nothing when there are no items.
- No inline `style` anywhere, so row virtualization by absolute positioning (TanStack Virtual) is not used. Server pages are capped at 200 rows; above 200 rows the table class `virtual` sets `content-visibility: auto` on rows as a best effort.

## Games and profiles pages

`features/games` and `features/profiles` own the `/games` and `/profiles` routes. Lists follow the list pattern (`useListSearch`); the games grid and table choice and the name overlay are `localStorage` preferences, not URL filters, because every URL filter is sent to the API as `filter[...]`. The API rejects keys it does not list with 400, so `GamesApi` and `ProfilesApi` pass their accepted filter keys (`source`, `os`, `has_servers`; `game_id`, `kind`) to `toListQuery`, which drops any other. Profile pages keep the document as a draft over the stored profile (`definition.ts` holds the pure edit helpers), save with `expected_version` and map `location: message` validation text onto the named setting. `UnsavedGuard` blocks leaving the page with `useBlocker`. `PriorityReorder` is the shared reorder list: pointer drag, Arrow keys on the handle and Move up and Move down buttons (WCAG 2.5.7). `RawFileEditor` lazy-loads CodeMirror 6 (pinned `@codemirror/*` packages; INI uses the `properties` legacy mode) and shows a notice instead of an editor for binary files. Syntax colors are classes over the theme tokens (`@lezer/highlight` tags in `RawFileEditorView`), since the CodeMirror palette only suits a white page. Version file uploads use `XMLHttpRequest` because `fetch` cannot report upload progress; they bypass the shared transport, so a session or step-up prompt does not retry them.

## Auth pages

The public pages live in `features/auth/` with thin route files under `routes/`; none of them is inside the `_authed` shell.

- `/login` loads `GET /api/v1/auth/providers` in its route loader (a failed lookup shows the form). `ProviderButtons` renders plain links to `/api/v1/auth/oidc/<slug>/start?return_to=...`, a full navigation on purpose because the server sets the binding cookie and redirects. The form is hidden when `sso_only` is on unless `?local=1` is set or no provider exists.
- `/login/sso` (`routes/login_.sso.tsx`; the trailing underscore keeps it from nesting under the login page) is where the server redirects after a provider round trip, with `flow`, `result`, `reason` and `return_to`. `validateSearch` runs `cleanReturnTo` again because the query string can be forged. On `result=ok` it reloads the session and goes to enrollment (`mfa_enrollment_required`), the code page (403 `mfa_required`) or the return path; on failure `ssoFailureMessage` maps the server's reason code to text. `ApiBindings` leaves the global 403 routing alone on this page so it can decide. A provider `redirect_url` is only opened when `safeProviderUrl` says it is https.
- `/mfa` is the sign-in challenge. `MfaCodeForm` (in `features/shell`) is the code and recovery-code form shared with the step-up dialog; `stretch` gives it the full-width buttons of the sign-in pages. `_authed` redirects to `/mfa` on 403 `mfa_required` and to `/account/mfa` while the session says `mfa_enrollment_required`, so no shell route renders before either is done.
- `/account/mfa` (`MFA_ENROLL_PATH`) is the enrollment page, outside the shell because the rest of the API refuses the session while enrollment is required. It asks for the current password first, shows the server-made QR (`qr_svg`) as an `<img>` with a `data:` source, so no inline style or script is involved, plus the manual key, confirms a code and shows the recovery codes once with copy and download. They are kept in component state only. An account without a password gets 403 `reauth_required` and is offered re-authentication at a provider that supports it (`reauth_supported`) or a fresh sign-in, then retries within 5 minutes.
- Email pages read the token from the URL fragment (`#token=...`, the form the server's emails use), never from the query, and remove it from the address bar: `/reset-password`, `/accept-invitation` and `/verify-email`. `/forgot-password` shows one fixed confirmation for every address. `GET /api/v1/auth/providers` carries `registration_enabled`: the sign-in page shows a "Create an account" link to `/register` only when it is true, and `/register` says "Registration is not open" up front when it is false. The server's 404 on submit stays as the fallback.
- `ReauthModal` (mounted in the root route) answers a 401 on any request except the session probe and `/api/v1/auth/*`: `ApiTransport` calls the `reauth` handler, the dialog signs the user in over the page that stays mounted (so route state and drafts survive), and the failed request is sent once more. A different account is refused and signed out again. Dismissing the dialog falls back to the redirect to `/login?return_to=...`.
- `features/email/SmtpSettingsForm` (`saveVariant="outlined"` on setup, where Finish is the filled button) edits the `smtp.*` settings (read from `GET /api/v1/settings`, saved with `PATCH`). Validate sends the unsaved values to `POST /api/v1/admin/smtp/validate`; Send test email saves what changed and then calls `POST /api/v1/admin/smtp/test`, because the server only tests the saved settings. The setup step unlocks Finish only after an accepted test and locks it again on any edit. The password is write-only: empty means keep. The switch for skipping certificate checks is worded "Trust all certificates (no verification)".
- Tests: component tests next to each form, and `e2e/auth.spec.ts` against the dev server with mocked `/api` answers. The real-server smoke clicks "Do this later" on the email step.

## Console and metrics components

`features/console` and `features/metrics` export reusable components from their `index.ts`; the server detail page mounts them. Their `api.ts` files alias the generated schema types (`toStream` narrows a line's stream string); query keys are `serverConsole` and `serverMetrics` in `lib/api/keys.ts`.

- `ansi.ts` turns a line into `{text, classes}` spans: SGR colors, bold and underline only. 256-color and truecolor values are folded onto the 16 theme tokens (`--ansi-N` in `Console.module.css`, built from `--gw-color-*`). All other escapes, C0 and C1 controls and bidi overrides are removed, and a line is cut at 4096 characters. Output is React text nodes; the only links are `http:` and `https:` URLs (`segments.ts`) with `rel="noopener noreferrer"`.
- `ConsoleBuffer` keeps at most 10 000 items (lines, gap markers, local notes) and ignores line numbers it already has. `useConsoleStream(serverId, step?)` subscribes through `useTopic` (`console:{id}` for the primary step, `console:{id}:{step}` for others), applies events to the buffer and publishes one snapshot per frame. The REST snapshot seeds the history and is fetched again on `resync_required`; non-primary steps have no snapshot and show only live lines.
- `LogList` is `role="log"` with `aria-live="off"` and is focusable for keyboard scrolling. It follows the end until the user scrolls up, then shows "Jump to latest (N new)". A separate visually hidden `role="status"` announces only "Following" and "Paused". Rows use `content-visibility: auto` instead of absolute-positioned virtualization, because inline `style` is blocked by the CSP. Search highlights matches, "Matches only" filters, wrap and timestamp switches, "Download visible" saves the buffer as text.
- `CommandInput` (also exported as `ConsoleInput`) is disabled with a visible reason when the server is stopped or `canWrite` is false. Enter sends, Up and Down walk an in-memory history of 100, Escape leaves the field (`onLeave`, default blur). The RCON switch shows when `rconAvailable` and the primary step is selected; replies are added to the console as local lines. `step` is sent with the input only for non-primary steps.
- `ConsoleView` shows the step selector only when `steps` has more than one entry. `LogViewer` lists the server's logs, shows the last 256 lines of one and links the full download. `XtermView` lazy-loads xterm.js (scrollback 5000, links only for http and https, game output re-encoded to color codes only).
- Metrics: `MetricsPanel` has a range selector (5m, 1h, 24h, 7d) and one `MetricChart` per metric (chart, text summary of current, average and maximum, and a "Show as table" switch). Network is hidden when the response says `network_available: false` and no live sample carries network figures. `TimeSeriesChart` is a plain SVG line chart (no chart library, no animation, no inline style) named by its `<title>`; its viewBox follows the rendered width, so axis text keeps its size in narrow columns. Live `server_metrics` events extend the 5m and 1h ranges, bounded to 2000 points.
- Tests: `ansi.test.ts`, `segments.test.ts`, `buffer.test.ts` (50k lines stay at the cap), `Console.test.tsx`, `Metrics.test.tsx`.

## Hosts pages

`features/hosts` owns `/hosts` and `/hosts/$hostId`. The list follows the list pattern (table or card view, a `localStorage` preference; server counts come from one servers query). `useHostLive` seeds from the host detail and then follows `host_metrics` on `host:{id}`; `host_presence` refetches the host queries. `useHostMetrics` mirrors `useServerMetrics` for the host history and reuses `RangeSelector` and `MetricChart` from `features/metrics`.

- `AddHostDialog` keeps the enrollment token only in component state, so closing the dialog drops it; the token is never put in a URL, a query cache or a log. There is no list-level host topic, so the waiting state polls `GET /api/v1/hosts` every 3 seconds and treats a host id that was not present when the token was made as the new host. `Connected: <name>` shows once that host is online. `InstallFromServerSlot` (per OS) is where the install-from-this-server methods mount; `HostUpdateSlot` is where the Woven update action mounts in the detail header. Both render nothing until then.
- `HostDetail` is the generated detail with `inventory` typed as the protocol `Inventory` (the schema leaves it an opaque object); the enrollment response is the generated `HostEnrollmentView`.
- Port ranges are validated client-side with the same rules as the server (`checkPortRanges`); the allocations table is built from the `ports` of the servers on the host.
- `HostWarnings` shows `HostDetail.warnings` (isolation_none in the danger style) and an expiring or expired `certificate_expires_at`; `HostDiagnostics` lists both. `RenameHostDialog` and the grants editor (`HostPermissions`) appear for `host.manage` and `host.permissions`.
- Tests: `Hosts.test.tsx` (format helpers, card, dialog, ports editor, detail page, warnings, rename, grants).

## Server pages

`features/servers` owns `/servers` and `/servers/$serverId`. `api.ts` holds the server, activity, backup, file, mod and grant calls (`ServersApi`, `BackupsApi`, `FilesApi`, `ModsApi`); the types are aliases of the generated schema; `EffectiveConfig` and `ServerChanges` keep a local `resolved` and `override` because the schema leaves both as opaque objects. File list, read and save answer 202 while the host is still working; `FilesApi` turns that into a `host_pending` error.

- Route: `serverSearchSchema` keeps `?tab=` (unknown values fall back to `overview`); tab changes push a history entry, so Back and reload restore the tab. The list route uses `serversSearchSchema` (`listSearchSchema` with `state`, `game_id`, `host_id`).
- `useServerLive` reads the server and follows `server:{id}`: `server_state` patches the cached detail, `activity` refreshes the activity query (and backups, mods and files when a command ends), `server_metrics` supplies the player count, and `removed` calls `onGone`. `topicQueries.server` refetches the detail and list on `resync_required`.
- `components/layout/FloatingToolbar` is `position: sticky` under the app bar (so it keeps the column width) and writes its height into `scroll-padding-top` of the document so a focused field is never hidden behind it (WCAG 2.4.11). `OverflowMenu` is the Radix dropdown used for Kill and for the narrow layout.
- Edit mode: `useServerDraft` holds the field drafts and the override overlay; Save sends one PATCH with only the changed fields and `expected_version`, a 412 `version_conflict` keeps the edits and refetches. `EditGuard` (router blocker plus `beforeunload`) blocks leaving the page while the draft or an open file is dirty; tab changes are not blocked, except that dirty file edits ask first. The override overlay comes from `GET /api/v1/profiles/{override_profile_id}`; when that is refused the configuration is read-only. Rows come from `rowsOfEffective` over the effective config and are rendered by `features/profiles/ConfigEditor`. `features/profiles/ProfileWarnings` lists resolve warnings and overlapping items here and on the profile page; `update_needed` of the effective config shows a notice above the tabs.
- Permissions: `useServerAccess(viewer, ownerId, summary)` reads `GET /api/v1/servers/{id}/permissions`. While the summary loads only what the session proves is allowed; with it, `hidden(verb)` removes the control. When the summary is unavailable (`null`) the old rule applies: allowed until the server answers 403, then switched off with the reason. Hosts use `useHostAccess` and `HOST_VERBS` the same way.
- Sharing: `features/people` holds `UserPicker` (debounced search of `GET /api/v1/users/lookup`, minimum 2 characters) and `AddGrantForm`, used by the server and host Permissions tabs and the ownership dialog.
- The Activity tab shows `SteamGuardPrompt` for an activity in phase `awaiting_steam_guard`; it posts to `/api/v1/activity/{id}/steam-guard`. `degraded_steps` of the server detail drives the degraded banner; the state reason is only a fallback.
- Console steps come from the effective config's launch steps (`consoleSteps`: steps for the host OS, primary is the marked one or the last in start order) and are passed to `ConsoleView`. A `degraded: a, b` state reason renders the degraded banner.
- Files: the tab is a directory browser with breadcrumbs next to a lazy CodeMirror editor (`RawFileEditor`). Saves send `expected_modified_at`; `stale_file` keeps the edit and offers a reload. Downloads and uploads first fetch a single-use transfer token. Uploads use `XMLHttpRequest` for progress.
- The Schedules tab mounts `SchedulesPanel` from `features/schedules`.
- Tests: `Servers.test.tsx` (helpers, header actions, live states, kill and delete confirmations, edit mode, tabs from the URL, activity cancel, mods warning, 403 handling).

## Dashboard

`features/dashboard` owns `/` (`routes/_authed/index.tsx`). `DashboardApi` reads `GET /api/v1/dashboard/summary` (counts and attention items over what the caller can see) next to the server and host lists. `SummaryTiles`, `AttentionList`, `ServerCard` and `HostCard` render them. `Live.tsx` mounts one `TopicWatch` per visible `server:{id}` and `host:{id}` topic; `server_state`, `host_presence` and `activity` events and `resync_required` refresh the dashboard queries (`refresh.ts`). `useStableOrder` freezes the card order while the pointer or focus is inside a group, so cards do not move under the cursor; new items join at the end.

## Create server wizard

`features/wizard` owns `/servers/new` (`routes/_authed/servers/new.tsx`). Steps are `game`, `host`, `settings` (profile and settings), `access` (credentials and ports) and `review` (`STEP_LABELS`, `steps.tsx`).

- `schema.ts` holds the per-step zod rules; they mirror the server's validation, which stays the authority. The options come from `GET /api/v1/servers/create-options`: host eligibility with reasons, a read-only port preview from the allocator, required acceptances and the definition's settings
- `useDraft.ts` (`DraftStore`) keeps the draft in `sessionStorage` under `gw.create-server.draft.<user id>`. The three passwords (`SecretField`) are never written to it
- `WizardApi.create` sends the request with an `Idempotency-Key` header, so a retry after a lost answer returns the first result (the server replays for 10 minutes and answers 422 when the key is reused with another body)
- Required settings are filled with the server's `default` as a real value when the options of the chosen game arrive; choosing another game resets them
- `HostPicker` and `PortPreview` show why a host is not eligible and which ports the server would get

## Game catalog

- `features/games/catalogApi.ts` (`CatalogApi`) holds the calls. `AddFromCatalogDialog` (Games page), `CatalogLinkSection` (game page) and `CatalogUpdatesNotice` (both) are the pages' parts; `Untested.tsx` supplies the mark, also used by the games grid and table and the create wizard. `AddAllGames` is the button with the question that starts `catalog.add_all`; the dialog and the settings section share it
- `features/admin/settings/GameCatalogSection` shows the catalog settings with the state from `GET /api/v1/catalog/status`; `catalog.custom_unsigned_url` has no field of its own, the confirmation writes it
- A default profile of a game with `managed_by` `catalog` or `upstream` renders read only with `FromCatalogNotice`
- `GameDetail` names the source of each text from `text_origins` and shows texts of Steam and the catalog as plain text. Only the text of a local game and an edited one may hold the markup of the store, which `SafeRichText` cleans
- `features/servers/MissingProgramOffer` offers a found program from a pending discovery report
- `features/shell/useCan` hides controls the signed-in account would be refused; tests pass a session to `renderWithApp`

## Schedules tab

`features/schedules` holds `SchedulesPanel` (mounted by the server page's Schedules tab), `ScheduleDialog` (cadence, action, warnings, missed-run policy), `RunsDialog` (bounded run history) and `form.ts` (the form model and its validation). The next run times shown in the dialog come from `POST /api/v1/servers/{id}/schedule-preview`, so the zone and DST rules stay on the server.

## Admin pages

Settings and jobs are shown under the names in `features/admin/labels.ts`; a key without an entry gets a name derived from it.

`routes/_authed/admin.tsx` is the layout of every admin page: it renders `AdminNav` (`features/admin/AdminNav.tsx`, which lists the sections the session may open) above the outlet. Each admin route calls `requireVerb(session, verb)` (`features/admin/guard.ts`) in `beforeLoad`, which throws `notFound()`; a `null` verb means Admin only. List and detail routes sit in folders (`admin/users/index.tsx`, `admin/users/$userId.tsx`, the same for roles) so the detail route is not nested under the list route.

- `features/admin/users`: `UsersPage` (shared list shell with status, type and role filters), `UserDetailPage` (roles, `ResetPasswordDialog`, MFA reset, disable and enable, `ServiceAccountTokens`), `InviteDialog`, `InvitationsPanel`, `ServiceAccountDialog`. `UsersApi.find` lists accounts for pickers. Actions follow the server's `manageable` flag and the actor's Admin status; refusals render through `ActionError` with the request id. `TokenSecret` keeps a new token's text and warnings on screen until the person ticks that they copied it. Emailing a reset link calls the public `POST /api/v1/auth/forgot`, so it carries the usual 30-minute link and answers the same whether or not mail goes out
- `features/admin/roles`: role list and editor; `PermissionChecklist` renders the catalog from `GET /api/v1/permissions/catalog` grouped by `group` and is reused for service-account token scopes. `editableVerbs` disables verbs the editor does not hold
- `features/admin/audit`: `AuditPage` keeps its filters, and the open event, in the URL (`auditSearchSchema`); dates are UTC days and `to` is inclusive. `auditCsv` writes the export: a leading apostrophe on formula starters (`=`, `+`, `-`, `@`, tab, carriage return) and quoting of separators. The export fetches at most 5,000 rows. `TroubleshootPage` looks a request id up in the audit trail
- `features/admin/jobs`: `JobsPage` polls every 2 seconds while a job runs; `useJobList` reads again for `job_run` events only, at most once a second (`lib/Throttle`), and `JobPage` polls the run history of an active run while the socket is not live; `ScheduleDialog` shows the server's validation text. `features/admin/security`: step-up switches over the `auth.stepup.*` settings
- `features/admin/ip-rules`: `IpRulesPage` (caller's address, rules table with client-side text search and action, source and status filters, active automatic blocks), `AddRuleDialog` and `RemoveRuleButton`. A 409 `ip_rule_locks_out_caller` renders `LockoutWarning` with the server's message and the recovery commands, and only a second, explicit button resends with `confirm_lockout`. Tests: `ip-rules/ip-rules.test.tsx`, `web/e2e/admin-ip-rules.spec.ts`
- Tests: `features/admin/pages.test.tsx` (account actions and visibility, token acknowledgment, checklist, step-up switches, jobs), `guard.test.ts`, `audit/audit.test.ts`, `jobs/format.test.ts`, `roles/groups.test.ts`
