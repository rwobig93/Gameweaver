#!/usr/bin/env bash
# Deletes old develop snapshots and dry-run uploads from the generic package registry, and prunes
# superseded copies of the latest pointer files, through the Packages API with the job token. Run
# by release:cleanup in scheduled pipelines.
#
# Usage: scripts/ci/cleanup-snapshots.sh [--dry-run] [--days <n>] [--package <name>]
#   --days     age in days after which a snapshot version is deleted; default 7; 0 deletes every version (only with --package gameweaver-dryrun)
#   --package  only this snapshot package (gameweaver-dev or gameweaver-dryrun) and no pointer pruning;
#              the release dry run clears its previous upload with --package gameweaver-dryrun --days 0
#   --dry-run  print every request instead of sending it (same as GW_DRY_RUN=1)
#
# Deletes: every version of the generic packages gameweaver-dev and gameweaver-dryrun created more
# than <n> days ago. Releases (gameweaver) are never touched.
# Prunes: in gameweaver-latest and gameweaver-dryrun-latest (version stable), every copy of a file
# name except the newest, which is the one clients download.
#
# Deleting packages and package files needs the Maintainer role; the job token acts as the owner
# of the pipeline schedule (docs/dev/release.md#publishing).
#
# Env: CI_API_V4_URL, CI_PROJECT_ID, CI_JOB_TOKEN, GW_API_URL, GW_DRY_RUN (scripts/lib/gitlab.sh)
# Exit: 0 done (also when there was nothing to delete); 1 a failed request.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/publish.sh
source "$GW_ROOT/scripts/lib/publish.sh"

readonly SNAPSHOT_PACKAGES=(gameweaver-dev gameweaver-dryrun)
readonly POINTER_PACKAGES=(gameweaver-latest gameweaver-dryrun-latest)

usage() { die "usage: scripts/ci/cleanup-snapshots.sh [--dry-run] [--days <n>] [--package <name>]"; }

# "id version created_at" of every version of a package; name filters are fuzzy, so match exactly.
package_versions() { # name
    gitlab_get_all "$(gitlab_project_url)/packages?package_type=generic&package_name=$1" "$WORK/packages"
    json_query "$WORK/packages" \
        'd.filter(p => p.name === a[0] && p.status !== "pending_destruction").map(p => [p.id, p.version, p.created_at].join(" "))' "$1"
}

delete_old_versions() { # name days
    local name="$1" days="$2" id version created code deleted=0 kept=0 cutoff
    cutoff="$(node -e 'process.stdout.write(String(Date.now() - Number(process.argv[1]) * 86400000))' "$days")"
    package_versions "$name" >"$WORK/versions"
    while read -r id version created; do
        [[ "$id" =~ ^[0-9]+$ ]] || die "unexpected package id $id"
        if [[ "$(node -e 'process.stdout.write(Date.parse(process.argv[1]) < Number(process.argv[2]) ? "old" : "new")' "$created" "$cutoff")" != old ]]; then
            kept=$((kept + 1))
            continue
        fi
        code="$(gitlab_request DELETE "$(gitlab_project_url)/packages/$id")" || exit 1
        gitlab_expect "$code" "deleting $name/$version" 204 404
        log_ok "deleted $name/$version (created $created)"
        deleted=$((deleted + 1))
    done <"$WORK/versions"
    log_info "$name: $deleted deleted, $kept kept (newer than $days days)"
}

prune_pointer() { # name
    local name="$1" id version _ fid code pruned=0
    package_versions "$name" >"$WORK/versions"
    while read -r id version _; do
        [[ "$version" == "$GW_LATEST_VERSION" && "$id" =~ ^[0-9]+$ ]] || continue
        gitlab_get_all "$(gitlab_project_url)/packages/$id/package_files" "$WORK/files"
        # Every copy except the newest (highest id) of each file name.
        json_query "$WORK/files" \
            'Object.values(d.filter(f => f.status !== "pending_destruction").reduce((m, f) => ((m[f.file_name] = m[f.file_name] || []).push(f), m), {})).flatMap(g => g.sort((x, y) => y.id - x.id).slice(1).map(f => f.id))' >"$WORK/old-copies"
        while read -r fid; do
            [[ "$fid" =~ ^[0-9]+$ ]] || die "unexpected package file id $fid"
            code="$(gitlab_request DELETE "$(gitlab_project_url)/packages/$id/package_files/$fid")" || exit 1
            gitlab_expect "$code" "deleting an old copy in $name" 204 404
            pruned=$((pruned + 1))
        done <"$WORK/old-copies"
    done <"$WORK/versions"
    log_info "$name: $pruned superseded file copies deleted"
}

main() {
    local dry="${GW_DRY_RUN:-0}" days=7 only=""
    while [[ $# -gt 0 ]]; do
        case "$1" in
            --dry-run) dry=1 ;;
            --days)
                [[ $# -ge 2 && "$2" =~ ^(0|[1-9][0-9]{0,3})$ ]] || usage
                days="$2"
                shift
                ;;
            --package)
                [[ $# -ge 2 && " ${SNAPSHOT_PACKAGES[*]} " == *" $2 "* ]] || usage
                only="$2"
                shift
                ;;
            *) usage ;;
        esac
        shift
    done
    [[ "$days" != 0 || "$only" == gameweaver-dryrun ]] || die "--days 0 is only allowed with --package gameweaver-dryrun"
    gitlab_init "$dry"
    WORK="$(mktemp -d)"
    trap 'gitlab_cleanup; rm -rf "${WORK:-}"' EXIT
    local name
    for name in "${SNAPSHOT_PACKAGES[@]}"; do
        if [[ -z "$only" || "$name" == "$only" ]]; then delete_old_versions "$name" "$days"; fi
    done
    if [[ -z "$only" ]]; then
        for name in "${POINTER_PACKAGES[@]}"; do prune_pointer "$name"; done
    fi
}

main "$@"
