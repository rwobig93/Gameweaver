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
