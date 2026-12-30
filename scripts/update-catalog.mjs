// Replaces crates/gw-server/catalog/, the copy of the game catalog that gw-server compiles in, by a
// published state of the catalog repository. Run it before a release (just update-catalog <commit>)
// and review the diff like any other change.
//
// It takes only commits of the branch `stable`. The signature of index.json must be of one of the
// keys in keys/catalog-signing*.pub, and every file of the commit must be the one the index names. An
// older publish than the present one is refused. Of the files only what the server uses is kept: the
// index with its signature, the entries and the list of Steam servers; COMMIT names the commit.
//
// Usage: node scripts/update-catalog.mjs <commit> [--repository <url or folder>]
//   <commit>       the full id of a commit of `stable`
//   --repository   where to fetch it from; the catalog on GitLab by default
//
// Needs git, minisign 2 and network access. Exit: 0 written or unchanged, 1 refused and nothing
// changed.
import { resolve } from "node:path";
import { parseArgs } from "node:util";
import { BuiltinCatalog, CatalogError, Publish } from "./lib/builtin-catalog.mjs";

const ROOT = resolve(import.meta.dirname, "..");
const REPOSITORY = "https://gitlab.wobig.tech/applications/gameweaver-catalog.git";

function main() {
	const { values, positionals } = parseArgs({ allowPositionals: true, options: { repository: { type: "string", default: REPOSITORY } } });
	const [commit, ...rest] = positionals;
	if (!/^[0-9a-f]{40}$/.test(commit ?? "") || rest.length > 0) {
		throw new CatalogError("usage: update-catalog <full id of a commit of the catalog's stable branch>");
	}
	const present = new BuiltinCatalog(ROOT);
	const publish = Publish.fetch(values.repository, commit, present.keys());
	try {
		const { added, removed, changed } = present.replace(publish);
		for (const [what, files] of Object.entries({ added, removed, changed })) {
			for (const file of files) {
				process.stdout.write(`${what}: ${file}\n`);
			}
		}
		process.stdout.write(`the built-in catalog is publish ${publish.index.sequence} (${commit})\n`);
	} finally {
		publish.discard();
	}
}

try {
	main();
} catch (error) {
	process.stderr.write(`update-catalog: ${error instanceof CatalogError ? error.message : (error.stack ?? error)}\n`);
	process.exitCode = 1;
}
