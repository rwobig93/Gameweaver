// Reads a published state of the game catalog and puts it into the source tree. Used by
// scripts/update-catalog.mjs and its test; no dependencies beyond Node, git and minisign.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";

const INDEX = "index.json";
const SIGNATURE = "index.json.minisig2";
const STEAM_SERVERS = "steam/servers.json";
/** The file of the built-in copy that names the commit it was taken from. */
const COMMIT = "COMMIT";
const LARGEST_TREE = 64 * 1024 * 1024;

/** A reason to refuse a publish that needs no stack trace. */
export class CatalogError extends Error {}

function run(program, args, options = {}) {
	try {
		return execFileSync(program, args, { stdio: ["ignore", "pipe", "pipe"], maxBuffer: LARGEST_TREE, ...options });
	} catch (error) {
		if (error.code === "ENOENT") {
			throw new CatalogError(`${program} is not on PATH`);
		}
		throw new CatalogError(`${program} ${args[0]} failed: ${String(error.stderr ?? "").trim() || error.message}`);
	}
}

/** The files below `dir`, `/`-separated and sorted. */
function filesOf(dir) {
	if (!existsSync(dir)) {
		return [];
	}
	return readdirSync(dir, { recursive: true, withFileTypes: true })
		.filter((entry) => !entry.isDirectory())
		.map((entry) => join(entry.parentPath, entry.name).slice(dir.length + 1).replaceAll("\\", "/"))
		.sort();
}

/** One checked publish: its index and the files the index names, by path. */
export class Publish {
	#work;

	constructor(work, commit, index, files) {
		this.#work = work;
		this.commit = commit;
		this.index = index;
		this.files = files;
	}

	/** Fetch `commit` of the branch `stable` of `repository` and check it against `keys` (files). */
	static fetch(repository, commit, keys) {
		const work = mkdtempSync(join(tmpdir(), "gw-catalog-"));
		try {
			const git = (...args) => run("git", ["--git-dir", join(work, "git"), ...args]);
			run("git", ["init", "--quiet", "--bare", join(work, "git")]);
			git("fetch", "--quiet", "--no-tags", "--", repository, "+refs/heads/stable:refs/heads/stable");
			const published = git("rev-list", "refs/heads/stable").toString().split("\n");
			if (!published.includes(commit)) {
				throw new CatalogError(`${commit} is not a commit of the branch stable`);
			}
			return new Publish(work, commit, ...Publish.#read(git, commit, keys, work));
		} catch (error) {
			rmSync(work, { recursive: true, force: true });
			throw error;
		}
	}

	static #read(git, commit, keys, work) {
		// "<mode> <type> <object>\t<path>", ended by NUL; blobs are read as they are stored.
		const files = new Map();
		for (const line of git("ls-tree", "-r", "-z", "--full-tree", commit).toString().split("\0").filter(Boolean)) {
			const [, mode, type, object, path] = /^(\d+) (\w+) ([0-9a-f]+)\t(.+)$/s.exec(line) ?? [];
			if (type !== "blob" || !["100644", "100755"].includes(mode)) {
				throw new CatalogError(`${path ?? line}: not a regular file`);
			}
			files.set(path, git("cat-file", "blob", object));
		}
		for (const needed of [INDEX, SIGNATURE, STEAM_SERVERS]) {
			if (!files.has(needed)) {
				throw new CatalogError(`the commit has no ${needed}`);
			}
		}
		const [file, signature] = [join(work, INDEX), join(work, SIGNATURE)];
		writeFileSync(file, files.get(INDEX));
		writeFileSync(signature, files.get(SIGNATURE));
		const refusals = [];
		const signed = keys.some((key) => {
			try {
				run("minisign", ["-V", "-q", "-m", file, "-x", signature, "-p", key]);
				return true;
			} catch (error) {
				refusals.push(error.message);
				return false;
			}
		});
		if (!signed) {
			throw new CatalogError(`the signature of ${INDEX} was refused\n${refusals.join("\n")}`);
		}

		const index = JSON.parse(files.get(INDEX).toString("utf8"));
		if (index.format !== "gameweaver-catalog-index" || !Number.isSafeInteger(index.sequence) || index.sequence < 1) {
			throw new CatalogError(`${INDEX} is not the index of a published catalog`);
		}
		const extra = new Set(files.keys());
		extra.delete(INDEX);
		extra.delete(SIGNATURE);
		for (const { path, size, sha256 } of index.files) {
			const content = files.get(path);
			if (!extra.delete(path) || content.length !== size || createHash("sha256").update(content).digest("hex") !== sha256) {
				throw new CatalogError(`${path}: missing or not the file of the index`);
			}
		}
		if (extra.size > 0) {
			throw new CatalogError(`${[...extra][0]}: not in the index`);
		}
		return [index, files];
	}

	/** The files a server compiles in, by path, and the name of the commit. */
	kept() {
		const kept = new Map([[COMMIT, Buffer.from(`${this.commit}\n`)]]);
		for (const path of [INDEX, SIGNATURE, STEAM_SERVERS, ...this.index.games.map((game) => game.path)]) {
			if (!this.files.has(path)) {
				throw new CatalogError(`${path}: named by the index and missing`);
			}
			kept.set(path, this.files.get(path));
		}
		return kept;
	}

	/** Remove the fetched repository. */
	discard() {
		rmSync(this.#work, { recursive: true, force: true });
	}
}

/** The copy of the catalog in the source tree `root`. */
export class BuiltinCatalog {
	constructor(root) {
		this.root = root;
		this.dir = join(root, "crates/gw-server/catalog");
	}

	/** The public keys a catalog may be signed with, as files. */
	keys() {
		return ["catalog-signing.pub", "catalog-signing-next.pub"].map((name) => join(this.root, "keys", name));
	}

	/** Number of the publish the copy was taken from; 0 when there is none. */
	sequence() {
		const file = join(this.dir, INDEX);
		return existsSync(file) ? JSON.parse(readFileSync(file, "utf8")).sequence : 0;
	}

	/** Put `publish` in place of the present copy; tells the paths that differ. */
	replace(publish) {
		if (publish.index.sequence < this.sequence()) {
			throw new CatalogError(`publish ${publish.index.sequence} is older than the present one, ${this.sequence()}`);
		}
		const kept = publish.kept();
		const before = new Map(filesOf(this.dir).map((path) => [path, readFileSync(join(this.dir, path))]));
		const [next, old] = [`${this.dir}.new`, `${this.dir}.old`];
		rmSync(next, { recursive: true, force: true });
		rmSync(old, { recursive: true, force: true });
		for (const [path, content] of kept) {
			mkdirSync(dirname(join(next, path)), { recursive: true });
			writeFileSync(join(next, path), content);
		}
		if (existsSync(this.dir)) {
			renameSync(this.dir, old);
		}
		renameSync(next, this.dir);
		rmSync(old, { recursive: true, force: true });
		return {
			added: [...kept.keys()].filter((path) => !before.has(path)),
			removed: [...before.keys()].filter((path) => !kept.has(path)),
			changed: [...kept].filter(([path, content]) => before.has(path) && !before.get(path).equals(content)).map(([path]) => path),
		};
	}
}
