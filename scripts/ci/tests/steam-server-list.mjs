// Tests of scripts/lib/steam-server-list.mjs with canned answers, without network: which servers get
// which game, what is left for a person, and that broken or hostile answers stop a run. Also checks
// that the committed list and overrides are readable.
//
// Usage: node --test scripts/ci/tests/steam-server-list.mjs
import assert from "node:assert/strict";
import { mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { test } from "node:test";
import { AppList, appId, cleanName, ListBuilder, ListFile, Mirror, NameRules, Overrides, PoliteClient, SOURCES, Valve } from "../../lib/steam-server-list.mjs";

const ROOT = resolve(import.meta.dirname, "../../..");
const DATA = join(ROOT, "crates/gw-server/catalogue/steam");
const rules = NameRules.fromRust(readFileSync(join(ROOT, "crates/gw-server/src/catalogue/steam/matcher.rs"), "utf8"));

const [GAME, APPLICATION, TOOL, DEMO, VIDEO] = [1, 2, 4, 8, 2048];
// id, name, type and, for servers, the parent the mirror names.
const APPS = [
	[1, "Valheim", GAME],
	[2, "Valheim Dedicated Server", TOOL, 1],
	[10, "Rust", GAME],
	[11, "Rust", VIDEO],
	[12, "Rust Dedicated Server", GAME],
	[20, "Twin", GAME],
	[21, "Twin", GAME],
	[22, "Twin Dedicated Server", TOOL],
	[30, "Foo", GAME],
	[31, "Foo Beta Dedicated Server", TOOL, 30],
	[32, "Foo Playtest", GAME],
	[33, "Foo Playtest Dedicated Server", TOOL, 32],
	[40, "Split: The Game", GAME],
	[41, "Split Dedicated Server - Windows", TOOL, 40],
	[42, "Split Dedicated Server - Linux", TOOL, 40],
	[50, "Pinned: The Long Name", GAME],
	[51, "Pinned Dedicated Server", TOOL],
	[60, "Tooling", APPLICATION],
	[61, "Tooling Dedicated Server", TOOL, 60],
	[70, "Nameless", GAME],
	[71, "Dedicated Server", TOOL, 70],
	[80, "Kept Out", GAME],
	[81, "Kept Out Dedicated Server", TOOL, 80],
	[90, "Trial Dedicated Server", TOOL, 91],
	[91, "Trial", DEMO],
	[95, "Old Name Dedicated Server", TOOL, 1],
];
const OVERRIDES = {
	pairs: [{ server_app_id: 51, game_app_id: 50, reason: "long name" }],
	exclude: [{ server_app_id: 81, reason: "test" }],
};

const csv = (apps) => apps.map(([id, name]) => `${id},"${name.replaceAll('"', '""')}"`).join("\n");
const reply = (body, status = 200) => new Response(body, { status });

/** Answers like the three sources; `asked` collects the addresses. */
function steam(asked = []) {
	return async (url) => {
		asked.push(url);
		if (url.startsWith(SOURCES.confirm)) {
			const ids = [...new URL(url).searchParams.values()].map(Number);
			// Valve renamed app 95 to something that is no server, and also sends an app nobody asked for.
			const apps = ids.map((id) => APPS.find((app) => app[0] === id)).filter(Boolean).map(([appid, name, app_type]) => ({ appid, name: appid === 95 ? "Renamed" : name, app_type }));
			return reply(JSON.stringify({ response: { apps: [...apps, { appid: 666, name: "Evil", app_type: GAME }] } }));
		}
		const id = Number(url.slice(SOURCES.info.length));
		const parent = APPS.find((app) => app[0] === id)?.[3];
		return reply(JSON.stringify({ status: "success", data: { [id]: { common: parent ? { parent: String(parent) } : {} } } }));
	};
}

const clientWith = (fetchImpl, options = {}) => new PoliteClient({ fetchImpl, interval: 0, backoff: 0, ...options });

function build(fetchImpl = steam()) {
	const client = clientWith(fetchImpl);
	const apps = AppList.parse(csv(APPS), 1);
	return new ListBuilder({ apps, valve: new Valve(client), mirror: new Mirror(client), rules, overrides: new Overrides(OVERRIDES) }).build();
}

test("servers get their game from an override, the parent or a unique game name", async () => {
	const { entries, unresolved, excluded } = await build();
	assert.deepEqual(
		entries.map((e) => [e.server_app_id, e.game_app_id]),
		[
			[2, 1],
			[12, 10],
			[51, 50],
			[71, 70],
		],
	);
	assert.deepEqual(entries[0], { server_app_id: 2, server_name: "Valheim Dedicated Server", game_app_id: 1, game_name: "Valheim" });
	const why = Object.fromEntries(unresolved.map((u) => [u.id, u.why]));
	assert.deepEqual(Object.keys(why).map(Number), [22, 31, 33, 41, 42, 61, 90, 95]);
	assert.match(why[22], /several games of that name: 20, 21/);
	assert.match(why[31], /beta, demo, test or tool/);
	assert.match(why[33], /beta, demo, test or tool/);
	assert.match(why[41], /another server of 40 .*none stands out/);
	assert.match(why[61], /parent 60 is no game/);
	assert.match(why[95], /no server name/);
	assert.deepEqual(excluded.map((e) => e.server_app_id), [81]);
});

test("the same answers give the same file, sorted by server", async () => {
	const [first, second] = [await build(), await build()];
	assert.equal(ListFile.render(first.entries), ListFile.render(second.entries));
	const ids = JSON.parse(ListFile.render(first.entries)).servers.map((e) => e.server_app_id);
	assert.deepEqual(ids, ids.toSorted((a, b) => a - b));
});

test("a refresh that loses many entries needs --force", () => {
	const entry = (id) => ({ server_app_id: id, server_name: "s", game_app_id: id + 1000, game_name: "g" });
	const before = Array.from({ length: 100 }, (_, i) => entry(i + 1));
	const loses = (n) => ListFile.compare(before, before.slice(n)).removed;
	assert.doesNotThrow(() => ListFile.checkDrop(before, loses(5), false));
	assert.throws(() => ListFile.checkDrop(before, loses(6), false), /6 of 100/);
	assert.doesNotThrow(() => ListFile.checkDrop(before, loses(6), true));
	const { added, changed } = ListFile.compare(before, [{ ...entry(1), game_name: "new" }, ...before.slice(1), entry(500)]);
	assert.deepEqual([added.length, changed.length], [1, 1]);
});

test("a short or malformed community copy is refused", () => {
	const lines = csv(APPS);
	assert.throws(() => AppList.parse(lines), /unusable/);
	assert.throws(() => AppList.parse("<html>not found</html>", 1), /unusable/);
	assert.throws(() => AppList.parse(`${lines}\n2,"Repeated"\nx,"No id"`, 1), /unusable/);
	const quoted = AppList.parse('7,"A ""quoted"" name\u0007"\r\n', 1);
	assert.equal(quoted.apps.get(7), 'A "quoted" name');
});

test("ids and names are checked", () => {
	for (const bad of ["0", "-1", "1e3", "4294967296", "abc", 1.5, null, undefined, {}]) {
		assert.equal(appId(bad), null, String(bad));
	}
	assert.equal(appId("258550"), 258550);
	assert.equal(cleanName(" a\u0000b\u202ec\n d "), "a b c d");
	assert.equal(cleanName("x".repeat(500)).length, 128);
	assert.equal(cleanName({}), "");
});

test("the client refuses other schemes, large bodies and error answers", async () => {
	const get = (answer, url = "https://example.test/a", cap = 10) => clientWith(async () => answer).get(url, cap);
	await assert.rejects(get(reply("x"), "http://example.test/a"), /not https/);
	await assert.rejects(get(reply("x".repeat(11))), /more than 10 bytes/);
	await assert.rejects(get(reply("", 404)), /HTTP 404/);
	let calls = 0;
	const flaky = clientWith(async () => reply("ok", (calls += 1) < 3 ? 429 : 200));
	assert.equal(await flaky.get("https://example.test/a", 10), "ok");
	assert.equal(calls, 3);
	const down = clientWith(async () => reply("", 503), { retries: 2 });
	await assert.rejects(down.get("https://example.test/a", 10), /failed 3 times/);
	let options;
	await clientWith(async (_, o) => {
		options = o;
		return reply("x");
	}).get("https://example.test/a", 10);
	assert.equal(options.redirect, "error");
});

test("a changed Valve or mirror answer stops the run", async () => {
	for (const body of ["{}", "not json", '{"response":{"apps":{}}}']) {
		await assert.rejects(build(async () => reply(body)), /Valve's answer/);
	}
	const valve = steam();
	await assert.rejects(build(async (url) => (url.startsWith(SOURCES.info) ? reply("<html>") : valve(url))), /not JSON/);
});

test("a work folder saves asking again", async () => {
	const dir = mkdtempSync(join(tmpdir(), "steam-list-"));
	try {
		const asked = [];
		for (let run = 0; run < 2; run += 1) {
			assert.ok(await clientWith(steam(asked), { cacheDir: dir }).get(`${SOURCES.info}2`, 1000));
		}
		assert.equal(asked.length, 1);
		assert.equal(readdirSync(dir).length, 1);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("overrides need unique ids and a reason", () => {
	const pair = { server_app_id: 1, game_app_id: 2, reason: "x" };
	for (const bad of [
		{ pairs: [{ ...pair, reason: "" }] },
		{ pairs: [{ ...pair, game_app_id: "2" }] },
		{ pairs: [pair, pair] },
		{ pairs: [pair], exclude: [{ server_app_id: 1, reason: "x" }] },
	]) {
		assert.throws(() => new Overrides(bad), /unique server ids/);
	}
});

test("the committed list matches the committed overrides", () => {
	const overrides = new Overrides(JSON.parse(readFileSync(join(DATA, "overrides.json"), "utf8")));
	const file = new ListFile(join(DATA, "servers.json"));
	const servers = new Map(file.read().map((e) => [e.server_app_id, e]));
	assert.equal(readFileSync(file.path, "utf8"), ListFile.render([...servers.values()]), "the file is what the script writes");
	for (const pair of overrides.pairs.values()) {
		assert.equal(servers.get(pair.server_app_id)?.game_app_id, pair.game_app_id, pair.reason);
	}
	for (const id of overrides.exclude.keys()) {
		assert.ok(!servers.has(id), `${id} is excluded by hand`);
	}
});
