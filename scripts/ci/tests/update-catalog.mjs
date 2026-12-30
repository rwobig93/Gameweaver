// Tests of scripts/lib/builtin-catalog.mjs on throwaway repositories signed with throwaway keys:
// what is kept, what is refused, and that a refused publish leaves the present copy as it is.
// Usage: node --test scripts/ci/tests/update-catalog.mjs (needs git and minisign 2, no network)
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, before, test } from "node:test";
import { BuiltinCatalog, CatalogError, Publish } from "../../lib/builtin-catalog.mjs";

let work;
let catalog;

/** A catalog repository with a branch `stable`. */
class Source {
	constructor(name) {
		this.dir = join(work, name);
		mkdirSync(this.dir);
		this.git("init", "--quiet", "--initial-branch", "stable");
		this.git("config", "core.autocrlf", "false");
	}

	git(...args) {
		const identity = ["-c", "user.name=Test", "-c", "user.email=test@example.test", "-c", "commit.gpgsign=false"];
		return execFileSync("git", [...identity, ...args], { cwd: this.dir }).toString().trim();
	}

	put(path, content) {
		mkdirSync(dirname(join(this.dir, path)), { recursive: true });
		writeFileSync(join(this.dir, path), content);
	}

	/** Commit `files` with an index of publish `sequence` signed with `key`; `tamper` runs after the signature. */
	publish(sequence, files, { key = "current", tamper = () => {} } = {}) {
		this.git("rm", "-rqf", "--ignore-unmatch", ".");
		const listed = Object.entries(files).map(([path, content]) => {
			this.put(path, content);
			return { path, size: Buffer.byteLength(content), sha256: createHash("sha256").update(content).digest("hex") };
		});
		const games = listed.filter((file) => file.path.endsWith("/game.json")).map((file) => ({ slug: file.path.split("/")[1], path: file.path }));
		this.put("index.json", `${JSON.stringify({ format: "gameweaver-catalog-index", sequence, files: listed, games }, null, 2)}\n`);
		const index = join(this.dir, "index.json");
		execFileSync("minisign", ["-S", "-q", "-W", "-s", join(work, `${key}.key`), "-m", index, "-x", `${index}.minisig2`], { stdio: "pipe" });
		tamper();
		this.git("add", "-A");
		this.git("commit", "--quiet", "--allow-empty", "-m", `publish: catalog ${sequence}`);
		return this.git("rev-parse", "HEAD");
	}
}

const FILES = { "README.md": "catalog\n", "games/one/game.json": "{}\n", "games/one/README.md": "one\n", "steam/servers.json": "[1]\n", "steam/overrides.json": "{}\n" };

const take = (source, commit) => {
	const publish = Publish.fetch(source.dir, commit, catalog.keys());
	try {
		return catalog.replace(publish);
	} finally {
		publish.discard();
	}
};

const snapshot = () =>
	Object.fromEntries(
		readdirSync(catalog.dir, { recursive: true, withFileTypes: true })
			.filter((entry) => entry.isFile())
			.map((entry) => join(entry.parentPath, entry.name))
			.sort()
			.map((path) => [path.slice(catalog.dir.length + 1).replaceAll("\\", "/"), readFileSync(path, "utf8")]),
	);

before(() => {
	work = mkdtempSync(join(tmpdir(), "gw-update-catalog-"));
	const root = join(work, "tree");
	mkdirSync(join(root, "crates/gw-server"), { recursive: true });
	mkdirSync(join(root, "keys"));
	catalog = new BuiltinCatalog(root);
	const [current, next] = catalog.keys();
	for (const [name, pub] of [
		["current", current],
		["next", next],
		["stranger", join(work, "stranger.pub")],
	]) {
		execFileSync("minisign", ["-G", "-W", "-f", "-s", join(work, `${name}.key`), "-p", pub], { stdio: "pipe" });
	}
});

after(() => rmSync(work, { recursive: true, force: true }));

test("a publish replaces the copy and only what the server uses is kept", () => {
	const source = new Source("replace");
	mkdirSync(join(catalog.dir, "builtin"), { recursive: true });
	writeFileSync(join(catalog.dir, "builtin/old.json"), "old");
	assert.equal(catalog.sequence(), 0);

	const first = source.publish(1, FILES);
	const { added, removed } = take(source, first);
	assert.deepEqual(removed, ["builtin/old.json"]);
	assert.deepEqual(added.sort(), ["COMMIT", "games/one/game.json", "index.json", "index.json.minisig2", "steam/servers.json"]);
	assert.equal(snapshot().COMMIT, `${first}\n`);
	assert.equal(catalog.sequence(), 1);
	assert.deepEqual(take(source, first), { added: [], removed: [], changed: [] });

	// The next key signs too, and an entry that is gone goes here as well.
	const { "games/one/game.json": gone, ...others } = FILES;
	const second = source.publish(2, { ...others, "games/two/game.json": gone, "steam/servers.json": "[2]\n" }, { key: "next" });
	const change = take(source, second);
	assert.deepEqual([change.added, change.removed], [["games/two/game.json"], ["games/one/game.json"]]);
	assert.equal(snapshot()["steam/servers.json"], "[2]\n");
	assert.ok(!existsSync(`${catalog.dir}.old`) && !existsSync(`${catalog.dir}.new`));

	const present = snapshot();
	assert.throws(() => take(source, first), /publish 1 is older than the present one, 2/);
	assert.deepEqual(snapshot(), present);
});

test("a publish that is not what the keys signed is refused and changes nothing", () => {
	const source = new Source("refused");
	const present = snapshot();
	const sequence = catalog.sequence() + 1;
	const changed = (path, content) => ({ tamper: () => source.put(path, content) });
	for (const [reason, files, options] of [
		[/signature of index.json was refused/, FILES, { key: "stranger" }],
		[/signature of index.json was refused/, FILES, changed("index.json", "{}\n")],
		[/games\/one\/game.json: missing or not the file/, FILES, changed("games/one/game.json", "{ }\n")],
		[/games\/three\/game.json: not in the index/, FILES, changed("games/three/game.json", "{}\n")],
		[/README.md: missing or not the file/, FILES, { tamper: () => rmSync(join(source.dir, "README.md")) }],
		[/has no steam\/servers.json/, { "README.md": "x" }, {}],
		[/not the index of a published catalog/, FILES, { sequence: 0 }],
	]) {
		const commit = source.publish(options.sequence ?? sequence, files, options);
		assert.throws(() => take(source, commit), (error) => error instanceof CatalogError && reason.test(error.message), String(reason));
	}
	const good = source.publish(sequence, FILES);
	source.git("checkout", "--quiet", "-b", "other");
	const elsewhere = source.publish(sequence, FILES);
	assert.throws(() => take(source, elsewhere), /not a commit of the branch stable/);
	assert.deepEqual(snapshot(), present);
	take(source, good);
	assert.equal(catalog.sequence(), sequence);
});
