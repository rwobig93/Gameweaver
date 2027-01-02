#!/usr/bin/env bash
# Checks that the Docker example works in every way its comments and the user guide describe, and
# publishes only the web and Woven ports:
# with SQLite as shipped, with the PostgreSQL parts uncommented, and with GAMEWEAVER_DIR. The
# PostgreSQL version must be the one the tests run on, with its data mounted where that image wants it.
#
# Usage: scripts/ci/check-compose.sh [<file>]
#   file  default packaging/docker/compose.example.yaml
#
# Uses `docker compose config`, which needs no Docker daemon and starts nothing. Needs docker with the
# compose plugin, and node.
# Exit: 0 ok; 1 Compose refuses the file, or a name, a path, a secret or the PostgreSQL version is
# not as described.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

readonly FILE="${1:-$GW_ROOT/packaging/docker/compose.example.yaml}"
require_cmd docker
require_cmd node
[[ -f "$FILE" ]] || die "no such file: $FILE"

# The first PostgreSQL service of the file is the one of test:rust.
tested_major="$(sed -n '/^ *- name: postgres:/{s/.*postgres:\([0-9]*\).*/\1/p;q;}' "$GW_ROOT/.gitlab/ci/test.yml")"
[[ -n "$tested_major" ]] || die "cannot find the PostgreSQL service image in .gitlab/ci/test.yml"
readonly tested_major

work="$(mktemp -d)"
trap 'rm -rf "${work:?}"' EXIT
mkdir -p "$work/project"

# Turns "# PostgreSQL, part N of 3:" and the commented lines after it into settings.
uncomment_postgres() {
    awk '
        /^ *# PostgreSQL, part [1-3] of 3:$/ { on = 1; parts++; print; next }
        on && /^ *# (- |  *|environment:|depends_on:)/ { sub(/# /, ""); print; next }
        { on = 0; print }
        END { exit parts == 3 ? 0 : 1 }
    ' "$1"
}

# check <label> <folder expected in every path> <profile or ""> [NAME=value ...]
check() {
    local label="$1" folder="$2" profile="$3"
    shift 3
    if ! (cd "$work/project" && env -u COMPOSE_PROJECT_NAME -u COMPOSE_FILE -u GAMEWEAVER_DIR \
        GAMEWEAVER_VERSION=0.0.1 COMPOSE_PROFILES="$profile" "$@" docker compose config --format json) >"$work/config.json"; then
        die "$label: Compose refuses the file"
    fi
    node - "$work/config.json" "$folder" "$profile" "$tested_major" <<'JS' || die "$label: the example is wrong"
const { readFileSync } = require("node:fs");
const [file, folder, profile, testedMajor] = process.argv.slice(2);
const config = JSON.parse(readFileSync(file, "utf8"));
const problems = [];
const ports = (name) =>
	(config.services[name]?.ports ?? []).map((port) => `${port.host_ip ?? "*"}:${port.published}:${port.target}`).sort().join(" ");
// The guide opens the web page from another machine, so neither port is bound to one address.
if (ports("gameweaver") !== "*:7080:7080 *:7443:7443") problems.push(`gameweaver publishes ${ports("gameweaver")}`);
if (ports("postgres") !== "") problems.push(`postgres publishes ${ports("postgres")}`);
if (config.name !== "gameweaver") problems.push(`the project is named ${config.name}`);
const expected = profile ? ["gameweaver", "postgres"] : ["gameweaver"];
const services = Object.keys(config.services).sort();
if (services.join() !== expected.join()) problems.push(`the services are ${services}`);
const inFolder = (path) => path.replaceAll("\\", "/").startsWith(`${folder}/`);
for (const [name, service] of Object.entries(config.services)) {
	const secrets = new Set((service.secrets ?? []).map((secret) => secret.target?.split("/").pop() ?? secret.source));
	for (const volume of service.volumes ?? []) {
		if (volume.type !== "bind" || !inFolder(volume.source)) problems.push(`${name}: ${volume.source} is not in ${folder}`);
	}
	for (const secret of service.secrets ?? []) {
		if (!inFolder(config.secrets[secret.source].file)) problems.push(`${name}: secret ${secret.source} is not in ${folder}`);
	}
	for (const [key, value] of Object.entries(service.environment ?? {})) {
		const used = /^\/run\/secrets\/(.+)$/.exec(value ?? "")?.[1];
		if (used && !secrets.has(used)) problems.push(`${name}: ${key} reads ${used}, which is not a secret of this service`);
	}
}
const server = config.services.gameweaver;
if (profile && !(server.depends_on?.postgres && server.environment?.GW__DATABASE__URL_FILE)) problems.push("gameweaver does not use PostgreSQL");
if (profile) {
	const { image, volumes } = config.services.postgres;
	const major = /^postgres:(\d+)/.exec(image)?.[1];
	if (major !== testedMajor) problems.push(`postgres: ${image} is not version ${testedMajor}, which the tests run on`);
	// The image refuses to start with a mount at the other path.
	const target = Number(major) >= 18 ? "/var/lib/postgresql" : "/var/lib/postgresql/data";
	if (!volumes?.some((volume) => volume.target === target)) problems.push(`postgres: nothing is mounted at ${target}`);
}
for (const problem of problems) console.error(problem);
process.exit(problems.length > 0 ? 1 : 0);
JS
    log_ok "$label"
}

here="$(cd "$work/project" && pwd -P)"
cp "$FILE" "$work/project/compose.yaml"
check "SQLite" "$here" ""
check "another folder" /opt/gameweaver "" GAMEWEAVER_DIR=/opt/gameweaver
uncomment_postgres "$FILE" >"$work/project/compose.yaml" || die "the file does not have the three parts marked for PostgreSQL"
check "PostgreSQL" "$here" postgres
check "PostgreSQL in another folder" /opt/gameweaver postgres GAMEWEAVER_DIR=/opt/gameweaver
