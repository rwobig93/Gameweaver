# Web app

React SPA in `web/`, built with Vite and served by the Rust backend in production.

## Toolchain

- Node 26.15.0 (`.node-version`), pnpm 12.29.0 (`packageManager`)
- React 19.3.1 with the React Compiler (`babel-plugin-react-compiler` 1.0.0 through `@rolldown/plugin-babel` 0.3.2 and `reactCompilerPreset` from `@vitejs/plugin-react` 6.3.1)
- Vite 8.4.4, TypeScript 6.0.3, Vitest 5.1.2 (jsdom), Testing Library, msw 3.0.11, Playwright 1.66.0 (`test:e2e`, no specs yet)
- Biome 2.6.11 for format and general lint; ESLint 10.17.0 with typescript-eslint 8.76.0 runs only `react-hooks` and `jsx-a11y` rules on `src`
- All versions are exact pins (no `^` or `~`)

## Scripts

`dev`, `build` (`tsc -b && vite build`), `typecheck`, `lint` (`biome check . && eslint src`), `format`, `test`, `test:e2e`. The dev server proxies `/api` and `/api/ws` to `http://127.0.0.1:8080`.

## Why TypeScript 6

typescript-eslint 8.76.0 declares the peer range `typescript >=4.8.4 <6.1.0`, so TypeScript stays on 6.0.x until typescript-eslint supports 7. `pnpm why typescript` must show only 6.0.x.

## Peer override

eslint-plugin-jsx-a11y 6.10.2 declares `eslint ^9` only. `overrides` with `eslint-plugin-jsx-a11y>eslint:peer` widens it to include ESLint 10; the plugin's rules run correctly under ESLint 10 (lint passes). Remove the override once the plugin declares ESLint 10 support.

## pnpm supply-chain settings

Configured in `web/pnpm-workspace.yaml` (pnpm 11+ names; `.npmrc` only carries registry and auth settings):

- `minimumReleaseAge: 4320` (minutes, 3 days); `minimumReleaseAgeExclude` lists the exact pins newer than that (`vite@8.4.4`, `msw@3.0.11`) and should be pruned as they mature
- `strictDepBuilds: true` and an empty `allowBuilds` map: dependency lifecycle scripts do not run, and an unreviewed build script fails the install; add `package: true` entries to allow one
- `blockExoticSubdeps: true`: transitive git or tarball dependencies are rejected
- `trustPolicy: no-downgrade`: install fails if a package's trust level dropped
- Frozen lockfile: pnpm defaults `frozenLockfile` to true in CI when a lockfile exists; CI should still run `pnpm install --frozen-lockfile` explicitly

`onlyBuiltDependencies` was removed in pnpm 11 in favour of `allowBuilds`. `VITE_` variables are public and must never carry secrets.

## Pinned below latest

- `@babel/core` and `@babel/runtime` 7.29.19, `@babel/plugin-transform-runtime` 7.29.18: the latest 7.29.20 was inside the release-age window; the plugin's peer range is `^7.29.0 || ^8.0.0-rc.1`
- `typescript` is held at 6.0.3 although 7.0.2 exists (see above)

## Styling

Plain CSS with custom properties; no Tailwind and no runtime CSS-in-JS. `web/src/styles/index.css` is the single global entry (imported in `main.tsx`) and pulls the files in layer order.

### Layers

`layers.css` fixes the cascade order: `tokens, themes, base, background, animations, effects, components, reduced-motion`. Every global rule lives inside its layer, so a later layer wins without specificity tricks. Component CSS Modules must wrap their rules in `@layer components`; unlayered CSS beats every layer and breaks theming and reduced motion. `@property` rules sit outside layers because they are global registrations.

### Tokens and themes

- `tokens.css` defines the Dark palette on `:root` as `--mud-palette-*` (the names the ported effect CSS reads, plus `-rgb` triplets for accents), semantic aliases `--gw-*`, a 4px spacing scale (`--gw-space-N`), radii (`--gw-radius` 3px, `--gw-radius-lg` 8px) and elevation shadows. New code uses the `--gw-*` aliases. Aliases are declared on `:root, [data-theme]`, so a nested element with its own `data-theme` re-resolves them.
- `themes.css` has one `[data-theme="..."]` block per theme: `dark`, `darker`, `hackerman`, `bright`, `custom-1`, `custom-2`, `custom-3`. Values come from the original app; unspecified tokens use the MudBlazor 8.11 palette defaults. `--mud-palette-border-opacity` (0.5) is a chosen value.
- Custom themes carry default colours in `themes.css` and are overridden at runtime by `CustomThemeStyle` in `features/theme/themes.ts`, which validates each value as `#RRGGBB` and writes it with `style.setProperty`. No `<style>` element and no `style` attribute is used, so the CSP needs no `unsafe-inline`.
- `ThemeProvider` writes `data-theme`, `data-gamer`, `data-motion` (`system`, `reduced`, `full`) and `data-hidden` on `<html>`. Choices persist in `localStorage` (`gw.theme`, `gw.gamer`, `gw.motion`) until the user preferences API replaces the store.

### Bright theme contrast changes

Bright is a real light theme (white surface, `#fafafa` background). The original light theme reused the dark palette slot with a `#616161` surface. These values were darkened because the original accents fail WCAG AA (4.5:1) as text on the light surfaces; a unit test (`themes.test.ts`) keeps them passing.

| Token | Original or default | Bright |
| --- | --- | --- |
| primary and app bar | `#1E88E5` (3.5:1) | `#1a75c5` |
| secondary | `#ff4081` | `#ce3468` |
| tertiary | `#1ec8a5` | `#137f68` |
| info | `#3299ff` | `#2674c2` |
| warning | `#ffa800` | `#9d6700` |
| error | `#f64e62` | `#c73f4f` |
| surface | `#616161` | `#ffffff` |

The other themes keep the original values. Known AA gaps there: Dark secondary text (about 4.4:1 on the background) and Hackerman secondary text (`#800080` on black, about 2.2:1).

### Effects

- `background.css`: the fixed dot-matrix background (`.background-perlin-noise`, rendered by `ThemeBackground`: `aria-hidden`, `pointer-events: none`, behind content) and the alternative colour-shift background. The mask image is `public/images/perlin-noise-mask.png`.
- `animations.css`: alert pulses and glows, status borders, and the Gamer Mode rainbow effects.
- `effects.css`: card tilt and lift, `darken-content`, section header borders, overlay helpers.
- `reduced-motion.css`: disables animations when the OS asks for reduced motion (unless `data-motion="full"`) or `data-motion="reduced"`, and pauses animations while `data-hidden` is set.

Gamer Mode effects (`.rainbow-text`, `.border-rainbow`, `.border-rainbow-glow`) only apply under `:root[data-gamer]`. Blurred halos (`.border-rainbow-glow`, `.border-status-default`) render on hover, and the rainbow glow also when the element has `data-running`; `.border-status-success` and `.border-status-error` always animate.

### Add an effect

1. Put the keyframes and class in the matching layer file, reading colours from `--mud-palette-*` or `--gw-*` so every theme recolours it.
2. Animate `transform`, `opacity` or registered custom properties; avoid layout properties.
3. If it loops forever, make sure the `reduced-motion.css` selectors cover it (they cover every element and pseudo-element) and keep blur-heavy pseudo-elements to hover or status states.
4. Add a sample to `features/theme/StylePreview.tsx`.

### Style preview

In development only, `/__style` shows the background, every effect, each theme and the theme, Gamer Mode and motion controls. `pnpm test:e2e` checks that no infinite animation runs under reduced motion (`getAnimations()`) and that no CSP violation or `style` attribute appears. First run needs `pnpm exec playwright install chromium`.

### Fonts and assets

Roboto 300, 400, 500 and 700 (latin subset, from `@fontsource/roboto` 5.3.1, OFL) are copied to `src/assets/fonts/` and declared in `styles/fonts.css`, so no third-party host is contacted. Default cover images and the favicon are in `public/`.
