# Brand assets

Audience: developers and coding agents.

Gameweaver icon, "braided portal", transparent variant: a thin outline and no background, so it reads on light and dark backgrounds.

| File | Use |
| --- | --- |
| `gameweaver-transparent.svg` | Full-detail master (72 px and up); the logo at the top of the root README |
| `gameweaver-transparent.ico` | Windows setup icon (`MUI_ICON`, `MUI_UNICON` in `packaging/windows/nsis/common.nsh`) |

Other copies, each in the place its consumer needs:

- `web/public/` holds the favicon, Apple touch icon, 192 and 512 px icons, maskable icons and `site.webmanifest`
- `web/src/assets/brand/gameweaver-small.svg` is the variant redrawn for 32 px and below, used in the app

The set was supplied by the project owner with these variants: `black` (on a black rounded square), `transparent` and `glow-dark-backgrounds` (dark backgrounds only), plus PNG, WebP, PDF, ICNS and mobile exports. Only what the product uses is committed. Ask the owner for the source set to add a variant.

Check every file before it is committed: SVG must hold no script, event handler, external reference, `<foreignObject>` or editor metadata, and `file` must agree with the extension. See [web assets](../../docs/dev/web.md#brand-assets).
