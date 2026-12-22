#!/usr/bin/env bash
# Documentation link check shared by local development and CI.
#
# Usage: scripts/ci/check-docs.sh [links|external]
#   links     (default) offline and deterministic; exits 1 on any finding:
#               - every relative link and image in README.md, CONTRIBUTING.md, AGENTS.md,
#                 SECURITY.md and docs/**/*.md resolves to a file or directory in the repository
#               - every #anchor matches a heading of the target Markdown file (GitLab heading ids:
#                 lowercase, letters, digits, hyphens and underscores kept, each space a hyphen,
#                 repeated headings numbered -1, -2)
#               - every docs/user and docs/dev page named in web/src exists, with a valid anchor
#   external  checks the http(s) links with HEAD requests and only reports; always exits 0.
#             Scheduled pipelines only: it sends nothing but the URL and no credentials.
#
# The script uses bash, git, find, grep and awk only (the pipeline image has no jq or python)
# and works with busybox awk. A tree that is not a git checkout is scanned with find.
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

cd "$GW_ROOT"

mode="${1:-links}"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT

# Every file of the tree (tracked plus untracked and not ignored), one path per line.
list_files() {
    if [[ -e .git ]] && git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
        git ls-files --cached --others --exclude-standard | while IFS= read -r path; do
            [[ -e "$path" ]] && printf '%s\n' "$path"
        done
    else
        find . \( -path ./.git -o -path ./temp -o -path ./target -o -path ./.cache -o -name node_modules \) -prune -o -type f -print | sed 's|^\./||'
    fi
}

# Docs named in the web app sources, as "<source file>:<line>:<target>" records.
list_web_doc_refs() {
    [[ -d web/src ]] || return 0
    find web/src -type f \( -name '*.ts' -o -name '*.tsx' \) ! -name '*.test.*' -exec grep -HnoE \
        'docs/(user|dev)/[A-Za-z0-9_./-]+\.md(#[A-Za-z0-9_-]+)?' {} + | sort || true
}

run_links() {
    list_files >"$scratch/files"
    list_web_doc_refs >"$scratch/web-refs"
    grep -E '\.md$' "$scratch/files" >"$scratch/md-files" || true

    mapfile -t md_files <"$scratch/md-files"
    [[ ${#md_files[@]} -gt 0 ]] || die "no Markdown files found"

    # The inventory is read in BEGIN so the program knows every existing path before it sees a link.
    awk -v webrefs="$scratch/web-refs" -v inventory="$scratch/files" '
    function in_scope(path) {
        return path == "README.md" || path == "CONTRIBUTING.md" || path == "AGENTS.md" ||
            path == "SECURITY.md" || path ~ /^docs\//
    }
    function dirname(path) {
        if (!match(path, /\/[^\/]*$/)) return ""
        return substr(path, 1, RSTART - 1)
    }
    # Joins a base directory and a relative path, resolving . and ..; returns "" above the root.
    function resolve(base, rel,    full, n, parts, i, out, depth) {
        full = (base == "" ? rel : base "/" rel)
        n = split(full, parts, "/")
        depth = 0
        for (i = 1; i <= n; i++) {
            if (parts[i] == "" || parts[i] == ".") continue
            if (parts[i] == "..") {
                if (depth == 0) return "!"
                depth--
                continue
            }
            out[++depth] = parts[i]
        }
        full = ""
        for (i = 1; i <= depth; i++) full = full (i > 1 ? "/" : "") out[i]
        return full
    }
    function slugify(text,    s) {
        s = text
        gsub(/!?\[/, "", s)
        gsub(/\]\([^)]*\)/, "", s)
        gsub(/<[^>]*>/, "", s)
        sub(/[ \t]+#+[ \t]*$/, "", s)
        sub(/^[ \t]+/, "", s)
        sub(/[ \t]+$/, "", s)
        s = tolower(s)
        gsub(/[^a-z0-9_ -]/, "", s)
        gsub(/ /, "-", s)
        return s
    }
    function add_link(file, line, target,    kind) {
        kind = (tolower(target) ~ /\.(png|jpe?g|gif|svg|webp)([?#].*)?$/) ? "image" : "link"
        nlinks++
        link_file[nlinks] = file
        link_line[nlinks] = line
        link_target[nlinks] = target
        link_kind[nlinks] = kind
    }
    function fail(file, line, msg) {
        printf "[fail] %s:%s: %s\n", file, line, msg > "/dev/stderr"
        failures++
    }
    function check(file, line, target, kind,    path, frag, hash, q, resolved, label) {
        label = (kind == "image" ? "image" : "link")
        if (target ~ /^[A-Za-z][A-Za-z0-9+.-]*:/) {
            external++
            return
        }
        if (target == "") {
            fail(file, line, "empty " label " target")
            return
        }
        hash = index(target, "#")
        path = (hash ? substr(target, 1, hash - 1) : target)
        frag = (hash ? substr(target, hash + 1) : "")
        q = index(path, "?")
        if (q) path = substr(path, 1, q - 1)
        gsub(/%20/, " ", path)
        if (path == "") resolved = file
        else if (path ~ /^\//) resolved = resolve("", substr(path, 2))
        else resolved = resolve(dirname(file), path)
        if (resolved == "!") {
            fail(file, line, label " leaves the repository: " target)
            return
        }
        if (resolved == "" || !(resolved in exists)) {
            fail(file, line, "missing " label " target: " target)
            return
        }
        if (kind == "image") {
            images++
            return
        }
        if (frag != "" && resolved ~ /\.md$/ && !((resolved SUBSEP frag) in anchors))
            fail(file, line, "missing anchor #" frag " in " resolved)
    }
    BEGIN {
        while ((getline path < inventory) > 0) {
            exists[path] = 1
            while (match(path, /\/[^\/]*$/)) {
                path = substr(path, 1, RSTART - 1)
                exists[path] = 1
            }
        }
        close(inventory)
    }
    FNR == 1 {
        nfiles++
        cur = FILENAME
        infence = 0
        delete seen
    }
    {
        line = $0
        if (line ~ /^[ \t]*(```|~~~)/) {
            infence = !infence
            next
        }
        if (infence) next
        if (line ~ /^#+[ \t]/) {
            hashes = line
            sub(/[ \t].*$/, "", hashes)
            if (length(hashes) <= 6) {
                text = line
                sub(/^#+[ \t]+/, "", text)
                id = slugify(text)
                n = seen[id]++
                anchors[cur SUBSEP (n ? id "-" n : id)] = 1
            }
        }
        while (match(line, /<a [^>]*(name|id)="[^"]*"/)) {
            tag = substr(line, RSTART, RLENGTH)
            sub(/^.*(name|id)="/, "", tag)
            sub(/"$/, "", tag)
            anchors[cur SUBSEP tag] = 1
            line = substr(line, RSTART + RLENGTH)
        }
        line = $0
        gsub(/`[^`]*`/, "", line)
        if (!in_scope(cur)) next
        while (match(line, /\]\([^)]*\)/)) {
            target = substr(line, RSTART + 2, RLENGTH - 3)
            line = substr(line, RSTART + RLENGTH)
            sub(/^[ \t]+/, "", target)
            if (target ~ /^</) {
                sub(/^</, "", target)
                sub(/>.*$/, "", target)
            } else {
                sub(/[ \t].*$/, "", target)
            }
            add_link(cur, FNR, target)
        }
        if (match(line, /^[ ]{0,3}\[[^]]+\]:[ \t]+[^ \t]+/)) {
            target = substr(line, RSTART, RLENGTH)
            sub(/^.*\]:[ \t]+/, "", target)
            add_link(cur, FNR, target)
        }
    }
    END {
        for (i = 1; i <= nlinks; i++) check(link_file[i], link_line[i], link_target[i], link_kind[i])
        checked_web = 0
        while ((getline rec < webrefs) > 0) {
            src = rec
            sub(/:.*$/, "", src)
            rest = rec
            sub(/^[^:]*:[0-9]+:/, "", rest)
            lineno = rec
            sub(/^[^:]*:/, "", lineno)
            sub(/:.*$/, "", lineno)
            check(src, lineno, "/" rest, "link")
            checked_web++
        }
        printf "[info] %d links and images in %d files checked, %d external skipped, %d web references checked\n",
            nlinks, nfiles, external, checked_web
        if (failures > 0) {
            printf "[fail] docs link check found %d problem(s)\n", failures > "/dev/stderr"
            exit 1
        }
        printf "[ ok ] docs link check passed\n"
    }
    ' "${md_files[@]}"
}

# Reports http(s) links that do not answer. Placeholders, loopback and example hosts are skipped.
# Never fails the job: remote sites go down for reasons that are not a documentation defect.
run_external() {
    require_cmd curl
    local urls=0 bad=0 url code
    list_files | grep -E '^(README|CONTRIBUTING|AGENTS|SECURITY)\.md$|^docs\/.*\.md$' | xargs grep -hoE 'https?://[^][ )>"`]+' 2>/dev/null |
        sed 's/[.,;:]*$//' | grep -vE '[<>{}]|\.\.\.|://(localhost|127\.|[^/]*\.(example|invalid|test)([:/]|$)|[^/]*example\.|host:|[^/.]+(:[0-9]+)?(/|$))' |
        sort -u >"$scratch/urls" || true
    while IFS= read -r url; do
        urls=$((urls + 1))
        code="$(curl --silent --output /dev/null --head --location --max-redirs 5 --proto '=https' \
            --connect-timeout 10 --max-time 20 --write-out '%{http_code}' --user-agent 'gameweaver-docs-linkcheck' \
            "$url" || true)"
        case "$code" in
        2* | 3*) ;;
        *)
            bad=$((bad + 1))
            log_warn "$url answered ${code:-no response}"
            ;;
        esac
    done <"$scratch/urls"
    log_info "$urls external links checked, $bad did not answer (report only)"
}

case "$mode" in
links) run_links ;;
external) run_external ;;
*) die "usage: check-docs.sh [links|external]" ;;
esac
