#!/usr/bin/env bash
# The form a project page must have to stand in a Markdown link of the release notes or
# description. Source this file; do not execute it.

[[ -z "${GW_PROJECT_URL_PATTERN:-}" ]] || return 0
readonly GW_PROJECT_URL_PATTERN='^https://[a-z0-9.-]+(:[0-9]{1,5})?(/[A-Za-z0-9._~-]+)+$'
