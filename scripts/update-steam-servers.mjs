// Refreshes crates/gw-server/catalogue/steam/servers.json, the list of Steam games with a dedicated
// server that gw-server compiles in. Run it before a release (just update-steam-servers), read what it
// prints and review the diff. Needs Node and network access; takes about 15 minutes.
//
// It downloads a community copy of Steam's app list (only here, never on a server), picks the apps
// that the sync's own name rules call servers, confirms names and types with Valve and finds each
// game through the app's parent or its exact name. Decisions that need a person go in
// crates/gw-server/catalogue/steam/overrides.json.
//
// Usage: node scripts/update-steam-servers.mjs [--force] [--dry-run] [--work-dir <dir>]
//   --force      write the list even when more than a few percent of the entries disappear
//   --dry-run    print the result without writing the list
//   --work-dir   keep the answers in <dir> and reuse those already there; by default they go to a
//                new folder under temp/steam-servers/, which is removed after a complete run
//
// Exit: 0 written or unchanged, 1 failed and nothing written.
import { mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { AppList, ListBuilder, ListError, ListFile, Mirror, NameRules, Overrides, PoliteClient, SOURCES, Valve } from "./lib/steam-server-list.mjs";

const ROOT = resolve(import.meta.dirname, "..");
const DATA = join(ROOT, "crates/gw-server/catalogue/steam");
const MATCHER = join(ROOT, "crates/gw-server/src/catalogue/steam/matcher.rs");
const APP_LIST_CAP = 48 * 1024 * 1024;

const log = (text) => process.stdout.write(`${text}\n`);

function section(title, rows, line) {
	if (rows.length > 0) {
		log(`\n${title} (${rows.length})`);
		for (const row of rows) {
			log(`  ${line(row)}`);
		}
	}
}

async function main() {
	const { values } = parseArgs({
		options: { force: { type: "boolean" }, "dry-run": { type: "boolean" }, "work-dir": { type: "string" } },
	});
	const temp = join(ROOT, "temp/steam-servers");
	mkdirSync(values["work-dir"] ?? temp, { recursive: true });
	const work = values["work-dir"] ? resolve(values["work-dir"]) : mkdtempSync(join(temp, "run-"));

	const client = new PoliteClient({ cacheDir: work });
	const rules = NameRules.fromRust(readFileSync(MATCHER, "utf8"));
	const overrides = new Overrides(JSON.parse(readFileSync(join(DATA, "overrides.json"), "utf8")));
	log("downloading the community copy of the app list");
	const apps = AppList.parse(await client.get(SOURCES.appList, APP_LIST_CAP));
	log(`${apps.apps.size} apps, ${apps.malformed} lines skipped`);
	const builder = new ListBuilder({ apps, valve: new Valve(client), mirror: new Mirror(client), rules, overrides, log });
	const { entries, unresolved, excluded } = await builder.build();

	const file = new ListFile(join(DATA, "servers.json"));
	const before = file.read();
	const { added, removed, changed } = ListFile.compare(before, entries);
	const pair = (e) => `${e.server_app_id} ${e.server_name} -> ${e.game_app_id} ${e.game_name}`;
	section("Unresolved", unresolved, (u) => `${u.id} ${u.name}: ${u.why}`);
	section("Kept out by hand", excluded, (e) => `${e.server_app_id}: ${e.reason}`);
	section("Added", added, pair);
	section("Removed", removed, pair);
	section("Changed", changed, pair);
	log(`\n${entries.length} entries: ${added.length} added, ${removed.length} removed, ${changed.length} changed; ${unresolved.length} unresolved`);

	ListFile.checkDrop(before, removed, values.force);
	if (values["dry-run"]) {
		log("dry run: nothing written");
	} else {
		file.write(entries);
		log(`written: ${file.path}`);
	}
	if (!values["work-dir"]) {
		rmSync(work, { recursive: true, force: true });
	}
}

try {
	await main();
} catch (error) {
	process.stderr.write(`update-steam-servers: ${error instanceof ListError ? error.message : (error.stack ?? error)}\n`);
	process.exitCode = 1;
}
