#!/usr/bin/env bash
# Syntax check for the CI and GitHub issue template YAML files with yq. Skips with a notice when yq is not
# installed; the full CI lint runs in the GitLab UI (CI/CD > Editor > Validate).
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

cd "$GW_ROOT"

if ! command -v yq >/dev/null 2>&1; then
    log_skip "yq not installed; skipping YAML syntax check"
    exit 0
fi

status=0
for file in .gitlab-ci.yml .gitlab/ci/*.yml .github/ISSUE_TEMPLATE/*.yml; do
    if yq eval '.' "$file" >/dev/null; then
        log_ok "$file"
    else
        log_error "$file is not valid YAML"
        status=1
    fi
done
exit "$status"
