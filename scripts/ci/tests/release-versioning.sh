#!/usr/bin/env bash
# Tests of scripts/ci/next-version.sh and scripts/ci/release-notes.sh against throwaway git
# repositories built from conventional commits. Needs git and git-cliff; no network.
#
# Usage: scripts/ci/tests/release-versioning.sh
# Exit: 0 all passed; 1 a check failed.
# shellcheck source=../../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../../lib/common.sh"

readonly NEXT="$GW_ROOT/scripts/ci/next-version.sh"
readonly NOTES="$GW_ROOT/scripts/ci/release-notes.sh"

require_cmd git
git cliff --version >/dev/null 2>&1 || die "missing required command: git-cliff"

WORK="$(mktemp -d)"
readonly WORK
trap 'rm -rf "$WORK"' EXIT

PASSED=0
FAILED=0
pass() { PASSED=$((PASSED + 1)); }
fail() {
    FAILED=$((FAILED + 1))
    log_error "$1"
}
expect_eq() { # description got want
    if [[ "$2" == "$3" ]]; then pass; else fail "$1 (got '$2', want '$3')"; fi
}
expect_in() { # description text needle
    if grep -qF -- "$3" <<<"$2"; then pass; else fail "$1 (wanted '$3' in: $2)"; fi
}
expect_not_in() {
    if grep -qF -- "$3" <<<"$2"; then fail "$1 (unexpected '$3' in: $2)"; else pass; fi
}

# A fresh repository in $WORK/<name>; prints its path.
new_repo() {
    local dir="$WORK/$1"
    mkdir -p "$dir"
    git -C "$dir" init --quiet --initial-branch=main
    git -C "$dir" config user.name tester
    git -C "$dir" config user.email tester@example.invalid
    git -C "$dir" config commit.gpgsign false
    git -C "$dir" config tag.gpgsign false
    printf '%s' "$dir"
}

# commit <repo> <message>
commit() {
    git -C "$1" commit --quiet --allow-empty -m "$2"
}

# next <repo>: runs next-version.sh; sets OUT (stdout) and prints nothing else.
next() {
    OUT="$(GW_REPO="$1" GW_OUT_DIR="$1/.out" bash "$NEXT" --no-fetch 2>/dev/null)"
}

# notes <repo> <version>: runs release-notes.sh and echoes RELEASE_NOTES.md.
notes() {
    GW_REPO="$1" GW_OUT_DIR="$1/.out" bash "$NOTES" "$2" >/dev/null 2>&1
}

# feat, fix and chore after a release
repo="$(new_repo bump)"
commit "$repo" "feat: first"
git -C "$repo" tag v0.1.0
commit "$repo" "feat(web): add alpha <b>"
commit "$repo" "fix: repair beta"
commit "$repo" "chore: tidy gamma"
commit "$repo" "docs: explain delta"
next "$repo"
expect_eq "feat after v0.1.0 bumps the minor" "$OUT" "0.2.0"
expect_eq "VERSION is written" "$(cat "$repo/.out/VERSION")" "0.2.0"
notes "$repo" 0.2.0
text="$(cat "$repo/.out/RELEASE_NOTES.md")"
expect_in "notes list the feature" "$text" "- **web:** Add alpha &lt;b>"
expect_in "notes list the fix" "$text" "- **general:** Repair beta"
expect_not_in "notes skip chore" "$text" "gamma"
expect_not_in "notes skip docs" "$text" "delta"
expect_not_in "notes show no commit type" "$text" "feat(web)"
expect_not_in "notes hold no raw html" "$text" "<b>"
expect_not_in "notes carry no title" "$text" "## 0.2.0"
expect_in "changelog starts with the new release" "$(cat "$repo/.out/CHANGELOG.md")" "## 0.2.0 - "
expect_in "changelog keeps older releases" "$(cat "$repo/.out/CHANGELOG.md")" "First"

# a fix alone bumps the patch
repo="$(new_repo fix)"
commit "$repo" "feat: first"
git -C "$repo" tag v0.3.1
commit "$repo" "fix: only"
next "$repo"
expect_eq "fix bumps the patch" "$OUT" "0.3.2"

# breaking change before 1.0: minor bump, listed first under Breaking changes
repo="$(new_repo breaking)"
commit "$repo" "feat: first"
git -C "$repo" tag v0.4.0
commit "$repo" "fix: small"
commit "$repo" "feat(api)!: drop the old route"
next "$repo"
expect_eq "breaking change before 1.0 bumps the minor" "$OUT" "0.5.0"
notes "$repo" 0.5.0
text="$(cat "$repo/.out/RELEASE_NOTES.md")"
expect_in "breaking section exists" "$text" "### Breaking changes"
breaking_line="$(grep -n 'Breaking changes' <<<"$text" | head -n 1 | cut -d: -f1)"
fixes_line="$(grep -n 'Fixes' <<<"$text" | head -n 1 | cut -d: -f1)"
if [[ "$breaking_line" -lt "$fixes_line" ]]; then pass; else fail "breaking changes come first"; fi
expect_in "breaking commit is listed" "$text" "- **api:** Drop the old route"

# entries are sorted by category within a section and stay oldest first within a category
repo="$(new_repo sorting)"
commit "$repo" "feat: first"
git -C "$repo" tag v0.1.0
commit "$repo" "feat(web): zulu change"
commit "$repo" "fix(woven): repair"
commit "$repo" "feat(server): server change"
commit "$repo" "feat: unscoped change"
commit "$repo" "feat(web): alpha change"
commit "$repo" "fix(ci): pipeline repair"
commit "$repo" "feat(auth): auth change"
notes "$repo" 0.2.0
text="$(cat "$repo/.out/RELEASE_NOTES.md" 2>/dev/null)"
expect_eq "entries are sorted by category within each section" "$(grep -E '^(###|-) ' <<<"$text")" "### What's new
- **auth:** Auth change
- **general:** Unscoped change
- **server:** Server change
- **web:** Zulu change
- **web:** Alpha change
### Fixes
- **ci:** Pipeline repair
- **woven:** Repair"

# breaking changes without a scope are listed under general, whatever the type
repo="$(new_repo breaking-unscoped)"
commit "$repo" "feat: first"
git -C "$repo" tag v0.1.0
commit "$repo" "feat(web)!: new layout"
commit "$repo" "refactor!: rename settings"
commit "$repo" "$(printf 'docs: retire the old format\n\nBREAKING CHANGE: the old format is gone')"
commit "$repo" "chore(api)!: remove the alias"
notes "$repo" 0.2.0
text="$(cat "$repo/.out/RELEASE_NOTES.md" 2>/dev/null)"
expect_eq "breaking changes share one sorted section" "$(grep -E '^(###|-) ' <<<"$text")" "### Breaking changes
- **api:** Remove the alias
- **general:** Rename settings
- **general:** Retire the old format
- **web:** New layout"

# a breaking refactor is not skipped
repo="$(new_repo breaking-refactor)"
commit "$repo" "feat: first"
git -C "$repo" tag v0.1.0
commit "$repo" "refactor(core)!: rename everything"
next "$repo"
expect_eq "breaking refactor releases" "$OUT" "0.2.0"

# nothing releasable: no VERSION
repo="$(new_repo none)"
commit "$repo" "feat: first"
git -C "$repo" tag v1.0.0
commit "$repo" "chore: tidy"
commit "$repo" "ci: tweak"
commit "$repo" "test: more"
commit "$repo" "not conventional at all"
next "$repo"
expect_eq "no releasable change prints nothing" "$OUT" ""
if [[ ! -e "$repo/.out/VERSION" ]]; then pass; else fail "$1"; fi

# a stale VERSION is removed
mkdir -p "$repo/.out"
echo 9.9.9 >"$repo/.out/VERSION"
next "$repo"
if [[ ! -e "$repo/.out/VERSION" ]]; then pass; else fail "$1"; fi

# the first release without any tag
repo="$(new_repo first)"
commit "$repo" "feat: one"
commit "$repo" "fix: two"
next "$repo"
expect_eq "first release is 0.1.0" "$OUT" "0.1.0"

# non-release tags are ignored
repo="$(new_repo tags)"
commit "$repo" "feat: first"
git -C "$repo" tag v0.1.0
git -C "$repo" tag v9.0.0-rc.1
git -C "$repo" tag latest
commit "$repo" "feat: second"
next "$repo"
expect_eq "pre-release and unrelated tags are ignored" "$OUT" "0.2.0"

# Release-Note and Upgrade-Note footers
repo="$(new_repo footers)"
commit "$repo" "feat: first"
git -C "$repo" tag v0.1.0
commit "$repo" "$(printf 'feat(web): internal wording\n\nBody text.\n\nRelease-Note: Friendly wording for users')"
commit "$repo" "$(printf 'fix: change the default\n\nUpgrade-Note: Set data_dir before upgrading <now>')"
next "$repo"
notes "$repo" "$OUT"
text="$(cat "$repo/.out/RELEASE_NOTES.md")"
expect_in "Release-Note replaces the subject" "$text" "- **web:** Friendly wording for users"
expect_not_in "internal subject is hidden" "$text" "Internal wording"
expect_in "upgrade notes section" "$text" "## Upgrade notes"
expect_in "upgrade note is listed and escaped" "$text" "- Set data_dir before upgrading &lt;now>"
head_line="$(head -n 1 <<<"$text")"
expect_eq "upgrade notes come first" "$head_line" "## Upgrade notes"

# a failing GitLab remote falls back to notes without merge request links
repo="$(new_repo remote-fail)"
commit "$repo" "feat: first"
git -C "$repo" tag v0.1.0
commit "$repo" "feat: linked change"
if warn_log="$(GITLAB_TOKEN=dummy-token-value CI_PROJECT_NAMESPACE=o CI_PROJECT_NAME=r CI_API_V4_URL=http://127.0.0.1:9/api/v4 \
    GW_REPO="$repo" GW_OUT_DIR="$repo/.out" bash "$NOTES" 0.2.0 2>&1)"; then pass; else fail "remote failure must not fail the notes"; fi
expect_in "remote failure is warned" "$warn_log" "merge request links are skipped"
expect_not_in "token is not logged" "$warn_log" "dummy-token-value"
expect_in "notes are written without the remote" "$(cat "$repo/.out/RELEASE_NOTES.md" 2>/dev/null)" "- **general:** Linked change"
expect_in "changelog is written without the remote" "$(cat "$repo/.out/CHANGELOG.md" 2>/dev/null)" "Linked change"

# a shallow clone is refused
repo="$(new_repo shallow-src)"
commit "$repo" "feat: one"
commit "$repo" "feat: two"
git clone --quiet --depth 1 "file://$repo" "$WORK/shallow" 2>/dev/null
if GW_REPO="$WORK/shallow" GW_OUT_DIR="$WORK/shallow/.out" bash "$NEXT" --no-fetch >/dev/null 2>&1; then
    fail "shallow clone must fail"
else
    pass
fi

if [[ "$FAILED" -gt 0 ]]; then
    die "$FAILED of $((PASSED + FAILED)) checks failed"
fi
log_ok "release versioning: $PASSED checks passed"
