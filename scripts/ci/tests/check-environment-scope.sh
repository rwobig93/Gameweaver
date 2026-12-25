#!/usr/bin/env bash
# Negative-case tests of scripts/ci/check-environment-scope.sh: each case copies a valid pipeline
# fixture, breaks one rule the guard enforces and expects the guard to fail with that rule's
# message. The guard is the only control that keeps the signing keys and the GitHub token away from
# other jobs.
#
# Usage: scripts/ci/tests/check-environment-scope.sh
# Exit: 0 all passed; 1 a check failed.
# The fixture text holds unexpanded CI variables on purpose.
# shellcheck disable=SC2016
# shellcheck source=../../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../../lib/common.sh"

readonly GUARD="$GW_ROOT/scripts/ci/check-environment-scope.sh"
readonly MAIN_RULE='    - if: $CI_PIPELINE_SOURCE == "push" && $CI_COMMIT_BRANCH == "main"'
readonly MIRROR_RULE='    - if: ($CI_PIPELINE_SOURCE == "push" || $CI_PIPELINE_SOURCE == "schedule") && $CI_COMMIT_BRANCH =~ /^(main|develop)$/'
readonly BACKFILL_RULE='    - if: $CI_PIPELINE_SOURCE == "web" && $CI_COMMIT_BRANCH == "develop" && $GITHUB_BACKFILL_VERSION'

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

ROOT_FILE=$'include:\n  - local: .gitlab/ci/jobs.yml\n'

# One allowed signing job, with `extra` lines appended to its body.
signing_job() { # name [extra-line...]
    local name="$1"
    shift
    printf '%s:\n  extends: [.linux]\n  stage: package\n  environment: production\n  rules:\n%s\n  script:\n    - echo sign\n' "$name" "$MAIN_RULE"
    printf '%s\n' "$@"
}

all_signing_jobs() {
    local job
    for job in release:sign-woven-bundle release:sign release:rpm-woven release:rpm-server; do
        signing_job "$job"
        printf '\n'
    done
}

# One allowed GitHub job.
github_job() { # name rule
    printf '%s:\n  extends: [.linux]\n  stage: publish\n  environment:\n    name: github\n    action: access\n  rules:\n%s\n  script:\n    - echo push\n\n' "$1" "$2"
}

base_jobs() {
    printf '.linux:\n  tags: [linux]\n\n'
    all_signing_jobs
    github_job mirror:github "$MIRROR_RULE"
    github_job release:github "$MAIN_RULE"
    github_job release:github-backfill "$BACKFILL_RULE"
    printf 'lint:\n  extends: [.linux]\n  script:\n    - echo lint\n'
}

# case_run <name> <jobs-file-text> [root-file-text]: builds the fixture checkout and runs the
# guard in it; sets OUT and STATUS.
case_run() {
    local dir="$WORK/$1"
    mkdir -p "$dir/scripts/ci" "$dir/scripts/lib" "$dir/.gitlab/ci"
    cp "$GUARD" "$dir/scripts/ci/"
    cp "$GW_ROOT/scripts/lib/common.sh" "$dir/scripts/lib/"
    printf '%s' "${3:-$ROOT_FILE}" >"$dir/.gitlab-ci.yml"
    printf '%s\n' "$2" >"$dir/.gitlab/ci/jobs.yml"
    STATUS=0
    OUT="$(bash "$dir/scripts/ci/check-environment-scope.sh" 2>&1)" || STATUS=$?
}

expect_pass() { # name jobs [root]
    case_run "$@"
    if [[ "$STATUS" -eq 0 ]]; then pass; else fail "$1: the valid fixture was refused: $OUT"; fi
}

expect_refused() { # name needle jobs [root]
    local name="$1" needle="$2"
    shift 2
    case_run "$name" "$@"
    if [[ "$STATUS" -eq 0 ]]; then
        fail "$name: the guard accepted it"
    elif grep -qF -- "$needle" <<<"$OUT"; then
        pass
    else
        fail "$name: refused without the expected message '$needle': $OUT"
    fi
}

BASE="$(base_jobs)"

expect_pass "valid fixture" "$BASE"
expect_pass "another job needs allowed jobs and has its own environment" \
    "$BASE"$'\n\nbuild:\n  extends: [.linux]\n  environment:\n    name: staging\n    action: prepare\n  needs:\n    - job: release:sign\n    - job: mirror:github\n  script:\n    - echo github'

# Jobs that must not name the environment at all.
expect_refused "another job declares production" "mentions production" \
    "$BASE"$'\n\nbuild:\n  extends: [.linux]\n  environment: production\n  script:\n    - echo build'
expect_refused "another job mentions production in a script" "mentions production" \
    "$BASE"$'\n\nbuild:\n  extends: [.linux]\n  script:\n    - echo "deploy to Production"'
expect_refused "an environment name with a variable" "declares environment" \
    "$BASE"$'\n\nbuild:\n  extends: [.linux]\n  environment: $DEPLOY_ENV\n  script:\n    - echo build'
expect_refused "an environment block with a variable name" "name with a variable" \
    "$BASE"$'\n\nbuild:\n  extends: [.linux]\n  environment:\n    name: review/$CI_COMMIT_REF_SLUG\n  script:\n    - echo build'
expect_refused "a template declares production" "mentions production" \
    "$BASE"$'\n\n.deploy:\n  environment: production'

# Reuse of an allowed job.
expect_refused "extends an allowed job" "reuses the signing job release:sign" \
    "$BASE"$'\n\nbuild:\n  extends: [release:sign]\n  script:\n    - echo build'
expect_refused "extends an allowed job in block form" "reuses the signing job release:sign" \
    "$BASE"$'\n\nbuild:\n  extends: release:sign\n  script:\n    - echo build'
expect_refused "extends an allowed job in a block list" "reuses the signing job release:sign" \
    "$BASE"$'\n\nbuild:\n  extends:\n    - release:sign\n  script:\n    - echo build'
expect_refused "extends an allowed job in quotes" "reuses the signing job release:sign" \
    "$BASE"$'\n\nbuild:\n  extends: ["release:sign"]\n  script:\n    - echo build'
expect_refused "references an allowed job" "reuses the signing job release:sign" \
    "$BASE"$'\n\nbuild:\n  script:\n    - !reference [release:sign, script]'
expect_refused "defines an allowed job twice" "is defined more than once" \
    "$BASE"$'\n\n'"$(signing_job release:sign)"

# Shape of the allowed jobs.
expect_refused "an allowed job is manual" "sets when, only, except or trigger" \
    "$(base_jobs | sed '/^release:sign:/,/^$/ s/^  stage: package$/  stage: package\n  when: manual/')"
expect_refused "an allowed job uses only" "sets when, only, except or trigger" \
    "$(base_jobs | sed '/^release:rpm-woven:/,/^$/ s/^  stage: package$/  stage: package\n  only:\n    - main/')"
expect_refused "an allowed job triggers a pipeline" "sets when, only, except or trigger" \
    "$(base_jobs | sed '/^release:rpm-server:/,/^$/ s/^  stage: package$/  stage: package\n  trigger: other\/project/')"
expect_refused "an allowed job runs on develop" "rules must be exactly" \
    "$(base_jobs | sed '/^release:sign:/,/^$/ s/"main"/"develop"/')"
expect_refused "an allowed job has a second rule" "rules must be exactly" \
    "$(base_jobs | sed '/^release:sign:/,/^$/ s/^  script:$/    - if: $CI_PIPELINE_SOURCE == "web"\n  script:/')"
expect_refused "an allowed job has no rules" "rules must be exactly" \
    "$(base_jobs | sed '/^release:sign:/,/^$/ { /^  rules:$/d; /CI_COMMIT_BRANCH == "main"/d }')"
expect_refused "an allowed job lost its environment" "must declare 'environment: production'" \
    "$(base_jobs | sed '/^release:rpm-woven:/,/^$/ { /^  environment: production$/d }')"
expect_refused "an allowed job names another environment" "must declare 'environment: production'" \
    "$(base_jobs | sed '/^release:sign-woven-bundle:/,/^$/ s/^  environment: production$/  environment: staging/')"
expect_refused "an allowed job uses an anchor" "uses an anchor, merge key or !reference" \
    "$(base_jobs | sed '/^release:sign:/,/^$/ s/^  stage: package$/  stage: \&stage/')"
expect_refused "an allowed job uses !reference" "uses an anchor, merge key or !reference" \
    "$(base_jobs | sed '/^release:sign:/,/^$/ s/^    - echo sign$/    - !reference [lint, script]/')"
expect_refused "an allowed job line carries an anchor" "the job line must be exactly" \
    "$(base_jobs | sed 's/^release:sign:$/release:sign: \&sign/')"
expect_refused "an allowed job extends a template with rules" "which sets rules" \
    "$(base_jobs | sed 's/^\.linux:$/.linux:\n  rules:\n    - when: always/')"
expect_refused "an allowed job extends a template with an environment" "which sets rules" \
    "$(base_jobs | sed 's/^  tags: \[linux\]$/  tags: [linux]\n  environment: staging/')"
expect_refused "an allowed job writes extends as a block list" "write extends as one inline list" \
    "$(base_jobs | sed '/^release:sign:/,/^$/ s/^  extends: \[\.linux\]$/  extends:\n    - .linux/')"
expect_refused "an allowed job extends an unknown template" "which is not defined" \
    "$(base_jobs | sed '/^release:sign:/,/^$/ s/^  extends: \[\.linux\]$/  extends: [.other]/')"

# The github environment: other jobs.
job_with() { # lines of the job body
    printf '%s\n\nbuild:\n  extends: [.linux]\n%s\n  script:\n    - echo build' "$BASE" "$1"
}
expect_refused "another job declares github" "declares environment github" "$(job_with $'  environment: github')"
expect_refused "another job declares github as a block" "declares environment github" \
    "$(job_with $'  environment:\n    name: github\n    action: access')"
expect_refused "another job declares github after the action" "declares environment github" \
    "$(job_with $'  environment:\n    action: access\n    name: github')"
expect_refused "another job declares github in a flow mapping" "only literal names" "$(job_with '  environment: {name: github}')"
expect_refused "another job declares github in quotes" "only literal names" "$(job_with '  environment: "github"')"
expect_refused "another job declares github in quotes in a block" "only literal names" "$(job_with $'  environment:\n    name: "github"')"
expect_refused "another job declares github with a comment" "only literal names" "$(job_with '  environment: github # x')"
expect_refused "another job folds the name" "only literal names" "$(job_with $'  environment:\n    name: >-\n      github')"
expect_refused "another job puts the name on the next line" "cannot read" "$(job_with $'  environment:\n    github')"
expect_refused "another job quotes the environment key" "cannot read" "$(job_with '  "environment": github')"
expect_refused "another job quotes the name key" "cannot read" "$(job_with $'  environment:\n    "name": github')"
expect_refused "another job is a flow mapping" "cannot read" "$BASE"$'\n\nbuild: {environment: github, script: [echo]}'
expect_refused "a template declares github" "declares environment github" "$BASE"$'\n\n.deploy:\n  environment: github'
expect_refused "a similar job name declares github" "declares environment github" \
    "$BASE"$'\n\nmirror:github-2:\n  environment: github\n  script:\n    - echo build'
expect_refused "a signing job declares github" "must declare 'environment: production'" \
    "$(base_jobs | sed '/^release:sign:/,/^$/ s/^  environment: production$/  environment: github/')"
expect_refused "another job names the token" "mentions WT_GITHUB_MIRROR_TOKEN" \
    "$(job_with $'  variables:\n    TOKEN: $WT_GITHUB_MIRROR_TOKEN')"
expect_refused "another job extends a GitHub job" "reuses the GitHub job mirror:github" \
    "$BASE"$'\n\nbuild:\n  extends: [mirror:github]\n  script:\n    - echo build'
expect_refused "another job extends a GitHub job in a block list" "reuses the GitHub job release:github-backfill" \
    "$BASE"$'\n\nbuild:\n  extends:\n    - release:github-backfill\n  script:\n    - echo build'
expect_refused "another job references the environment of a GitHub job" "reuses the GitHub job release:github" \
    "$BASE"$'\n\nbuild:\n  environment: !reference [release:github, environment]\n  script:\n    - echo build'

# The github environment: shape of the allowed jobs.
in_job() { base_jobs | sed "/^$1:\$/,/^\$/ $2"; } # job sed-command
expect_refused "a GitHub job is defined twice" "mirror:github is defined more than once" \
    "$BASE"$'\n\n'"$(github_job mirror:github "$MIRROR_RULE")"
expect_refused "the mirror runs in merge requests" "mirror:github: rules must be exactly" \
    "$(in_job mirror:github 's/"schedule"/"merge_request_event"/')"
expect_refused "the mirror runs on any branch" "mirror:github: rules must be exactly" \
    "$(in_job mirror:github 's/ && $CI_COMMIT_BRANCH.*//')"
expect_refused "the release job runs on develop" "release:github: rules must be exactly" "$(in_job release:github 's/"main"/"develop"/')"
expect_refused "the backfill runs without a version" "release:github-backfill: rules must be exactly" \
    "$(in_job release:github-backfill 's/ && $GITHUB_BACKFILL_VERSION//')"
expect_refused "a GitHub job is manual" "sets when, only, except or trigger" \
    "$(in_job release:github-backfill 's/^  stage: publish$/  stage: publish\n  when: manual/')"
expect_refused "a GitHub job makes a deployment" "must declare 'environment: name: github action: access'" \
    "$(in_job mirror:github '{ /^    action: access$/d }')"
expect_refused "a GitHub job declares its environment twice" "must declare 'environment: name: github action: access'" \
    "$(in_job mirror:github 's/^  stage: publish$/  stage: publish\n  environment: staging/')"
expect_refused "a GitHub job declares production" "mentions production" "$(in_job mirror:github 's/name: github/name: production/')"
expect_refused "a GitHub job uses !reference" "uses an anchor, merge key or !reference" \
    "$(in_job release:github 's/^    - echo push$/    - !reference [lint, script]/')"

# The pipeline files themselves.
expect_refused "a remote include" "has a remote, project or component include" \
    "$BASE" $'include:\n  - local: .gitlab/ci/jobs.yml\n  - remote: https://example.invalid/jobs.yml\n'
expect_refused "a project include" "has a remote, project or component include" \
    "$BASE" $'include:\n  - local: .gitlab/ci/jobs.yml\n  - project: other/project\n    file: jobs.yml\n'
expect_refused "a template include" "has a non-local include" \
    "$BASE" $'include:\n  - local: .gitlab/ci/jobs.yml\n  - template: Jobs/SAST.gitlab-ci.yml\n'
expect_refused "an unreadable top-level line" "unreadable top-level line" \
    "$BASE"$'\n\nthis line is not a job'
expect_refused "a missing include file" "which does not exist" \
    "$BASE" $'include:\n  - local: .gitlab/ci/missing.yml\n'

# The repository's own pipeline passes.
if (cd "$GW_ROOT" && bash "$GUARD" >/dev/null 2>&1); then pass; else fail "the repository's pipeline files are refused"; fi

printf '\n%d passed, %d failed\n' "$PASSED" "$FAILED"
[[ "$FAILED" -eq 0 ]]
