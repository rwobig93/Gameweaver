// Builds the list of Steam dedicated servers that gw-server compiles in. Imported by
// scripts/update-steam-servers.mjs and its test; no dependencies beyond Node.
//
// Everything fetched is untrusted: hosts and schemes are fixed, redirects are refused, answers are
// capped in size and only parsed, ids must be positive integers and names lose control characters.
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

const MIB = 1024 * 1024;

/** Where the three sources live. */
export const SOURCES = Object.freeze({
	appList: "https://raw.githubusercontent.com/NearlyTRex/SteamAppIDList/main/steamcmd_appid.csv",
	confirm: "https://api.steampowered.com/ICommunityService/GetApps/v1/",
	info: "https://api.steamcmd.net/v1/info/",
});

export const SCHEMA_VERSION = 1;
/** Share of the current entries that may disappear before a refresh stops. */
export const MAX_DROP = 0.05;
/** A complete community copy holds far more apps than this. */
export const MIN_APPS = 200_000;
const USER_AGENT = "steam-server-list-updater/1.0 (maintenance script, few requests)";
const CONFIRM_BATCH = 100;
const MAX_NAME = 128;
const MAX_APP_ID = 2 ** 32 - 1;
/** `app_type` of a released or upcoming game in Valve's answer. */
const TYPE_GAME = 1;

/** A problem the maintainer has to look at; the message is all they need. */
export class ListError extends Error {}

/** `value` as a Steam app id, or null when it is none. */
export function appId(value) {
	const id = typeof value === "string" && /^\d{1,10}$/.test(value) ? Number(value) : value;
	return Number.isSafeInteger(id) && id > 0 && id <= MAX_APP_ID ? id : null;
}

/** `value` on one line without control and formatting characters, cut to a sane length. */
export function cleanName(value) {
	if (typeof value !== "string") {
		return "";
	}
	const kept = value
		.replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Co}\p{Cs}]/gu, " ")
		.replace(/\s+/gu, " ")
		.trim();
	return [...kept].slice(0, MAX_NAME).join("").trim();
}

/** Fetches from fixed https hosts, one request at a time, with a pause between them. */
export class PoliteClient {
	#next = 0;

	/**
	 * With `cacheDir`, answers are kept there and read back instead of asking again, so an
	 * interrupted run continues where it stopped.
	 */
	constructor({ fetchImpl = fetch, interval = 1000, backoff = 60_000, retries = 3, timeout = 60_000, cacheDir = null } = {}) {
		this.fetchImpl = fetchImpl;
		this.interval = interval;
		this.backoff = backoff;
		this.retries = retries;
		this.timeout = timeout;
		this.cacheDir = cacheDir;
	}

	async get(url, cap) {
		const file = this.cacheDir && join(this.cacheDir, `${createHash("sha256").update(url).digest("hex")}.body`);
		if (file && existsSync(file)) {
			return readFileSync(file, "utf8");
		}
		const body = await this.#fetch(url, cap);
		if (file) {
			writeFileSync(`${file}.part`, body);
			renameSync(`${file}.part`, file);
		}
		return body.toString("utf8");
	}

	async #fetch(url, cap) {
		const { protocol, host } = new URL(url);
		if (protocol !== "https:") {
			throw new ListError(`refusing ${url}: not https`);
		}
		for (let attempt = 0; ; attempt += 1) {
			await this.#pause();
			let problem;
			try {
				const response = await this.fetchImpl(url, {
					headers: { "user-agent": USER_AGENT },
					redirect: "error",
					signal: AbortSignal.timeout(this.timeout),
				});
				if (response.status === 200) {
					return await PoliteClient.#read(response, cap, host);
				}
				await response.body?.cancel();
				problem = `HTTP ${response.status}`;
				if (response.status !== 429 && response.status < 500) {
					throw new ListError(`${host} answered ${problem}`);
				}
			} catch (error) {
				if (error instanceof ListError) {
					throw error;
				}
				problem = error.cause?.code ?? error.name;
			}
			if (attempt >= this.retries) {
				throw new ListError(`${host} failed ${attempt + 1} times, last with ${problem}`);
			}
			await new Promise((resolve) => setTimeout(resolve, this.backoff * (attempt + 1)));
		}
	}

	static async #read(response, cap, host) {
		const chunks = [];
		let size = 0;
		for await (const chunk of response.body) {
			size += chunk.length;
			if (size > cap) {
				throw new ListError(`${host} sent more than ${cap} bytes`);
			}
			chunks.push(chunk);
		}
		return Buffer.concat(chunks);
	}

	async #pause() {
		const wait = this.#next - Date.now();
		if (wait > 0) {
			await new Promise((resolve) => setTimeout(resolve, wait));
		}
		this.#next = Date.now() + this.interval;
	}
}

/** The name rules of the server's sync, with the phrases read from its source so they cannot drift. */
export class NameRules {
	constructor(servers, excluded) {
		this.servers = servers;
		this.excluded = excluded;
	}

	static fromRust(source) {
		const list = (name) => {
			const match = new RegExp(`const ${name}: &\\[&str\\] = &\\[([^\\]]*)\\]`).exec(source);
			const items = [...(match?.[1] ?? "").matchAll(/"([^"]+)"/g)].map((m) => m[1]);
			if (items.length === 0) {
				throw new ListError(`the sync source no longer declares ${name}`);
			}
			return items;
		};
		return new NameRules(list("DEFAULT_SERVER_PATTERNS"), list("DEFAULT_EXCLUDED_PATTERNS"));
	}

	static words(name) {
		return name
			.toLowerCase()
			.split(/[^\p{Alphabetic}\p{N}]+/u)
			.filter(Boolean);
	}

	isServer(name) {
		const lower = name.toLowerCase();
		return this.servers.some((phrase) => lower.includes(phrase));
	}

	/** The words of `name` without the first server phrase, joined by spaces. */
	base(name) {
		const words = NameRules.words(name);
		for (const phrase of this.servers) {
			const run = NameRules.words(phrase);
			const at = words.findIndex((_, i) => run.every((word, j) => words[i + j] === word));
			if (at >= 0) {
				words.splice(at, run.length);
				break;
			}
		}
		return words.join(" ");
	}

	/** Whether `name` marks a beta, demo, test or tool build. */
	isBuild(name) {
		const text = ` ${NameRules.words(name).join(" ")} `;
		return [...this.excluded, "developer build", "dev build"].some((phrase) => text.includes(` ${NameRules.words(phrase).join(" ")} `));
	}
}

/** The community copy: every app Steam knows, by id and by the words of its name. */
export class AppList {
	constructor(apps, malformed = 0) {
		this.apps = apps;
		this.malformed = malformed;
	}

	/** Reads lines of `id,"name"`; a quote inside a name is doubled. */
	static parse(csv, minimum = MIN_APPS) {
		const apps = new Map();
		let malformed = 0;
		for (const line of csv.split("\n")) {
			if (line.trim() === "") {
				continue;
			}
			const match = /^(\d{1,10}),"((?:[^"]|"")*)"\r?$/.exec(line);
			const id = appId(match?.[1]);
			if (id === null || apps.has(id)) {
				malformed += 1;
				continue;
			}
			const name = cleanName(match[2].replaceAll('""', '"'));
			if (name) {
				apps.set(id, name);
			}
		}
		if (apps.size < minimum || malformed > apps.size / 100) {
			throw new ListError(`the community copy is unusable: ${apps.size} apps, ${malformed} malformed or repeated lines`);
		}
		return new AppList(apps, malformed);
	}

	/** Ids of the server apps by name, ascending. */
	servers(rules) {
		return [...this.apps]
			.filter(([, name]) => rules.isServer(name))
			.map(([id]) => id)
			.sort((a, b) => a - b);
	}

	/** Ids per name for the apps that are no servers, limited to the names in `wanted`. */
	byName(rules, wanted) {
		const index = new Map();
		for (const [id, name] of this.apps) {
			if (rules.isServer(name)) {
				continue;
			}
			const base = rules.base(name);
			if (wanted.has(base)) {
				index.set(base, [...(index.get(base) ?? []), id]);
			}
		}
		return index;
	}
}

/** Asks Valve for the names and types of given ids; the endpoint cannot list. */
export class Valve {
	#known = new Map();

	constructor(client, url = SOURCES.confirm) {
		this.client = client;
		this.url = url;
	}

	/** Loads `ids`; those Valve does not name stay unknown. */
	async load(ids) {
		const open = [...new Set(ids)].filter((id) => !this.#known.has(id)).sort((a, b) => a - b);
		for (let at = 0; at < open.length; at += CONFIRM_BATCH) {
			const batch = open.slice(at, at + CONFIRM_BATCH);
			const query = batch.map((id, i) => `appids%5B${i}%5D=${id}`).join("&");
			const body = await this.client.get(`${this.url}?${query}`, 4 * MIB);
			for (const id of batch) {
				this.#known.set(id, null);
			}
			for (const app of Valve.#parse(body)) {
				const id = appId(app?.appid);
				const name = cleanName(app?.name);
				if (batch.includes(id) && name) {
					this.#known.set(id, { id, name, type: Number.isSafeInteger(app.app_type) ? app.app_type : 0 });
				}
			}
		}
	}

	static #parse(body) {
		let apps;
		try {
			apps = JSON.parse(body)?.response?.apps;
		} catch {
			apps = undefined;
		}
		if (!Array.isArray(apps)) {
			throw new ListError("Valve's answer holds no apps; the endpoint may have changed");
		}
		return apps;
	}

	/** `{ id, name, type }`, or null when Valve does not name the app. */
	get(id) {
		return this.#known.get(id) ?? null;
	}

	/** The app when Valve says it is a game. */
	game(id) {
		const app = this.get(id);
		return app?.type === TYPE_GAME ? app : null;
	}
}

/** Reads the parent of an app from the mirror of SteamCMD's app info. */
export class Mirror {
	constructor(client, url = SOURCES.info) {
		this.client = client;
		this.url = url;
	}

	async parent(id) {
		const body = await this.client.get(`${this.url}${id}`, 4 * MIB);
		try {
			return appId(JSON.parse(body)?.data?.[id]?.common?.parent);
		} catch {
			throw new ListError(`the app info of ${id} is not JSON`);
		}
	}
}

/** The hand-kept decisions: pairs nothing else finds, and servers that stay out. */
export class Overrides {
	constructor({ pairs = [], exclude = [] } = {}) {
		this.pairs = new Map(pairs.map((p) => [p.server_app_id, p]));
		this.exclude = new Map(exclude.map((e) => [e.server_app_id, e]));
		const ids = [...pairs, ...exclude].map((entry) => entry.server_app_id);
		const valid =
			[...ids, ...pairs.map((p) => p.game_app_id)].every((id) => typeof id === "number" && appId(id) !== null) &&
			[...pairs, ...exclude].every((entry) => cleanName(entry.reason) !== "") &&
			new Set(ids).size === ids.length;
		if (!valid) {
			throw new ListError("the overrides need unique server ids, game ids and a reason for each entry");
		}
	}
}

/** Turns the three sources into entries and a list of what needs a person. */
export class ListBuilder {
	constructor({ apps, valve, mirror, rules, overrides, log = () => {} }) {
		Object.assign(this, { apps, valve, mirror, rules, overrides, log });
	}

	/** `{ entries, unresolved, excluded }`, each sorted by server id. */
	async build() {
		const { rules, overrides, valve } = this;
		const ids = [...new Set([...this.apps.servers(rules), ...overrides.pairs.keys()])].filter((id) => !overrides.exclude.has(id)).sort((a, b) => a - b);
		this.log(`${ids.length} apps are servers by name; confirming them with Valve`);
		await valve.load(ids);
		const unresolved = [];
		const note = (id, why) => unresolved.push({ id, name: valve.get(id)?.name ?? this.apps.apps.get(id) ?? "", why });
		const named = [];
		for (const id of ids) {
			const app = valve.get(id);
			if (app && rules.isServer(app.name)) {
				named.push(app);
			} else {
				note(id, app ? "Valve's name is no server name" : "Valve does not name it");
			}
		}

		this.log("reading the parents");
		const parents = new Map();
		for (const [done, app] of named.entries()) {
			if (!overrides.pairs.has(app.id)) {
				parents.set(app.id, await this.mirror.parent(app.id));
			}
			if (done > 0 && done % 100 === 0) {
				this.log(`${done} of ${named.length} read`);
			}
		}
		const sameName = this.apps.byName(rules, new Set(named.map((app) => rules.base(app.name)).filter(Boolean)));
		await valve.load([...[...overrides.pairs.values()].map((p) => p.game_app_id), ...[...parents.values()].filter(Boolean), ...[...sameName.values()].flat()]);

		const pairs = [];
		for (const server of named) {
			const found = this.#gameOf(server, parents.get(server.id), sameName.get(rules.base(server.name)) ?? []);
			if (typeof found === "string") {
				note(server.id, found);
			} else {
				pairs.push({ server, game: found });
			}
		}
		const entries = this.#onePerGame(pairs, note);
		const byId = (a, b) => a.id - b.id;
		return { entries, unresolved: unresolved.sort(byId), excluded: [...overrides.exclude.values()] };
	}

	/** The game of `server`, or why there is none. */
	#gameOf(server, parent, sameName) {
		const pinned = this.overrides.pairs.get(server.id);
		if (pinned) {
			return this.valve.game(pinned.game_app_id) ?? "the game of its override is no game";
		}
		const exact = sameName.map((id) => this.valve.game(id)).filter(Boolean);
		const game = this.valve.game(parent) ?? (exact.length === 1 ? exact[0] : null);
		if (!game) {
			const parentText = parent ? `parent ${parent} is no game or not public; ` : "";
			return `${parentText}${exact.length === 0 ? "no game of that name" : `several games of that name: ${exact.map((g) => g.id).join(", ")}`}`;
		}
		if (this.rules.isServer(game.name)) {
			return `its game ${game.id} is a server itself`;
		}
		if (this.rules.isBuild(server.name) || this.rules.isBuild(game.name)) {
			return `looks like a beta, demo, test or tool build, game ${game.id} (${game.name}); add an override if it is a game of its own`;
		}
		return game;
	}

	/** The catalogue holds one server app per game: a pinned pair wins, then the one named after the game. */
	#onePerGame(pairs, note) {
		const groups = new Map();
		for (const pair of pairs) {
			groups.set(pair.game.id, [...(groups.get(pair.game.id) ?? []), pair]);
		}
		const kept = [];
		for (const group of groups.values()) {
			const pinned = group.filter((p) => this.overrides.pairs.has(p.server.id));
			const named = group.filter((p) => this.rules.base(p.server.name) === this.rules.base(p.game.name));
			const winner = [pinned, named, group].find((list) => list.length === 1)?.[0];
			if (winner) {
				kept.push(winner);
			}
			for (const pair of group.filter((p) => p !== winner)) {
				note(pair.server.id, `another server of ${pair.game.id} (${pair.game.name})${winner ? `, which has ${winner.server.id}` : ", none stands out"}`);
			}
		}
		return kept
			.map(({ server, game }) => ({ server_app_id: server.id, server_name: server.name, game_app_id: game.id, game_name: game.name }))
			.sort((a, b) => a.server_app_id - b.server_app_id);
	}
}

/** The committed list: one entry per line, sorted, so a refresh gives a readable diff. */
export class ListFile {
	constructor(path) {
		this.path = path;
	}

	read() {
		return existsSync(this.path) ? JSON.parse(readFileSync(this.path, "utf8")).servers : [];
	}

	static render(entries) {
		const lines = entries.map((entry) => `    ${JSON.stringify(entry)}`).join(",\n");
		return `{\n  "schema_version": ${SCHEMA_VERSION},\n  "servers": [\n${lines}\n  ]\n}\n`;
	}

	write(entries) {
		mkdirSync(dirname(this.path), { recursive: true });
		writeFileSync(`${this.path}.part`, ListFile.render(entries));
		renameSync(`${this.path}.part`, this.path);
	}

	/** What differs between two lists; an entry whose names or game changed counts as changed. */
	static compare(before, after) {
		const [old, now] = [before, after].map((list) => new Map(list.map((e) => [e.server_app_id, e])));
		return {
			added: after.filter((e) => !old.has(e.server_app_id)),
			removed: before.filter((e) => !now.has(e.server_app_id)),
			changed: after.filter((e) => old.has(e.server_app_id) && JSON.stringify(old.get(e.server_app_id)) !== JSON.stringify(e)),
		};
	}

	/** Refuses a refresh that loses many entries, which means a source is broken rather than Steam. */
	static checkDrop(before, removed, force) {
		if (!force && removed.length > before.length * MAX_DROP) {
			throw new ListError(`${removed.length} of ${before.length} entries would disappear; check the sources, then use --force if this is right`);
		}
	}
}
