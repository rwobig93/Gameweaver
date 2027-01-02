#!/usr/bin/env bash
# Keeps colors, shadows, radii, font sizes and spacing in web/src/styles/: fails on a literal anywhere else in web/src.
# Usage: check-styles.sh [directory]   (default web/src)
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

src="${1:-$GW_ROOT/web/src}"
[[ -d "$src" ]] || die "not a directory: $src"
cd "$src"

# Files that may hold literals of one kind, as "kind path" lines:
# themes.ts and themeFile.ts work on color values (custom themes are data, derived at runtime),
# ThemeEditor.tsx gives the native color input the hex value it requires,
# Donut.tsx sizes text in the units of its SVG viewBox, not in page type sizes,
# DataTable, Choice, TextField and Shell reserve the room of a control or bar, whose size does not follow the density.
EXCEPTIONS="
color features/theme/themes.ts
shadow features/theme/themes.ts
color features/account/themeFile.ts
color features/account/ThemeEditor.tsx
font-size features/hosts/Donut.tsx
spacing components/data/DataTable.module.css
spacing components/ui/Choice.module.css
spacing components/ui/TextField.module.css
spacing features/shell/Shell.module.css
"

# Gaps, paddings and margins come from the --gw-space scale, which the compact density tightens; 0, 1px, 2px and -1px are hairlines
SPACING_PROPERTY='(^|[^a-zA-Z0-9_-])((row-|column-)?gap|rowGap|columnGap|(padding|margin)(-[a-z]+)*|(padding|margin)([A-Z][a-z]+)*)[[:space:]]*:'
RAW_LENGTH='(([3-9]|[1-9][0-9]+|[0-9]*\.[0-9]+|[0-9]+\.[0-9]+)px|([0-9]*\.)?[0-9]*[1-9][0-9]*(\.[0-9]+)?(rem|em|pt|ch|vh|vw))'

# A percentage radius is a shape and 0 sets none, so only lengths count as a raw radius
declare -A PATTERNS=(
    [spacing]="$SPACING_PROPERTY[^;}{]*[ :(\"'-]$RAW_LENGTH"
    [color]='#([0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{3,4})([^0-9a-zA-Z_-]|$)|(^|[^a-zA-Z-])(rgba?|hsla?|hwb|lab|lch|oklab|oklch)\([[:space:]]*[0-9.]|(color|background|background-color|border|border-color|fill|stroke|outline)[[:space:]]*:[^;]*[ :](white|black|red|green|blue|yellow|orange|purple|gr[ae]y)([^a-zA-Z-]|$)'
    [shadow]='(box-shadow|text-shadow|boxShadow|textShadow)[[:space:]]*:[[:space:]]*["'\'']?-?[0-9]|drop-shadow\([[:space:]]*-?[0-9]|--[a-z-]*(shadow|elevation)[a-z0-9-]*["'\'']?[[:space:]]*:[[:space:]]*["'\'']?-?[0-9]'
    [radius]='(border(-[a-z]+)*-radius|borderRadius)[[:space:]]*:[^;]*([1-9][0-9]*|\.[0-9]+)(px|rem|em|pt)|borderRadius[[:space:]]*[:=][[:space:]]*["'\''{]?[1-9]'
    [font-size]='(font-size|fontSize)[[:space:]]*[:=][[:space:]]*["'\''{]?\.?[0-9]|(^|[^a-z-])font[[:space:]]*:[^;]*[0-9](px|rem|em|pt|%)'
)

failed=0
for kind in color shadow radius font-size spacing; do
    pattern="${PATTERNS[$kind]}"
    while IFS= read -r match; do
        [[ -n "$match" ]] || continue
        file="${match%%:*}"
        file="${file#./}"
        grep -qxF "$kind $file" <<<"$EXCEPTIONS" && continue
        # A feature query names a color only to probe for support
        [[ "$match" == *"@supports"* ]] && continue
        log_error "raw $kind: ${match#./}"
        failed=1
    # find and plain grep -E only: the CI image is Alpine, whose grep has no --include
    done < <(find . \( -name styles -o -name test \) -prune -o -type f \( -name '*.css' -o -name '*.ts' -o -name '*.tsx' \) \
        ! -name '*.test.ts' ! -name '*.test.tsx' -exec grep -nE "$pattern" /dev/null {} + || true)
done

((failed == 0)) || die "use a token from web/src/styles/ (see docs/dev/web.md#tokens-and-themes)"
log_ok "no raw colors, shadows, radii, font sizes or spacing outside styles/"
