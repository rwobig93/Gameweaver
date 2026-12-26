// Renders THIRD_PARTY_LICENSES.md from the cargo-about JSON and the pnpm licence listing of the
// production web dependencies. Run by scripts/ci/licenses.sh; no dependencies beyond Node.
//
// Usage: node render.mjs --rust <cargo-about.json> --web <pnpm-licenses.json> --about <about.toml>
//                        --deny <deny.toml> --policy <policy.json> --out <file>
//
// Fails (exit 1, nothing written) when
//   - the accepted list of about.toml differs from the allow list of deny.toml,
//   - a Rust crate or web package has a licence outside the accepted lists, or none,
//   - a listing is empty,
//   - a data entry of policy.json has a licence outside the accepted list or no text beside it.
import { readFileSync, writeFileSync, existsSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { parseArgs } from "node:util";

function fail(message) {
	process.stderr.write(`render-licenses: ${message}\n`);
	process.exit(1);
}

// The quoted strings of the first `key = [ ... ]` array at or after `from`.
function tomlList(text, key, from = 0) {
	const match = new RegExp(`^${key}\\s*=\\s*\\[([^\\]]*)\\]`, "m").exec(text.slice(from));
	if (!match) {
		fail(`no ${key} list found`);
	}
	return [...match[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
}

// SPDX expression check: an OR needs one fully accepted alternative, an AND needs all terms.
function accepts(expression, accepted) {
	const alternatives = expression.replace(/[()]/g, " ").split(/\s+OR\s+/i);
	return alternatives.some((alternative) =>
		alternative
			.trim()
			.split(/\s+AND\s+/i)
			.every((term) => accepted.has(term.trim())),
	);
}

// A fence longer than any backtick run in the text, so licence text cannot end the block early.
function fenced(text) {
	const longest = Math.max(2, ...[...text.matchAll(/`+/g)].map((m) => m[0].length));
	const fence = "`".repeat(longest + 1);
	return `${fence}text\n${text.replace(/\s+$/, "")}\n${fence}\n`;
}

function normalize(text) {
	return text.replace(/\r\n/g, "\n").replace(/\s+$/, "");
}

const compare = (a, b) => (a < b ? -1 : a > b ? 1 : 0);

function renderRust(rust, accepted) {
	const groups = new Map();
	let crates = 0;
	const seen = new Set();
	for (const license of rust.licenses) {
		if (!accepted.has(license.id)) {
			fail(`cargo-about reports licence ${license.id}, which is not on the accepted list`);
		}
		for (const use of license.used_by) {
			const pkg = use.crate;
			// Workspace members (no registry source) are Gameweaver itself; LICENSE covers them.
			if (!pkg.source) {
				continue;
			}
			const key = `${pkg.name} ${pkg.version}`;
			if (!seen.has(key)) {
				seen.add(key);
				crates += 1;
			}
			const text = normalize(license.text);
			const groupKey = `${license.id}\n${text}`;
			if (!groups.has(groupKey)) {
				groups.set(groupKey, { id: license.id, text, used: new Map() });
			}
			groups.get(groupKey).used.set(key, pkg.repository ?? "");
		}
	}
	if (crates === 0) {
		fail("the cargo-about listing holds no third-party crates");
	}
	const counts = new Map();
	for (const group of groups.values()) {
		counts.set(group.id, (counts.get(group.id) ?? 0) + group.used.size);
	}
	const out = [`## Rust crates\n\n${crates} crates in the release dependency graph (all four release targets, without build-only and dev-only crates).\n\n`];
	out.push("| Licence | Crates |\n|---|---|\n");
	for (const id of [...counts.keys()].sort(compare)) {
		out.push(`| ${id} | ${counts.get(id)} |\n`);
	}
	out.push("\n");
	const sorted = [...groups.values()].sort((a, b) => compare(a.id, b.id) || compare([...a.used.keys()].sort(compare)[0], [...b.used.keys()].sort(compare)[0]));
	for (const group of sorted) {
		const names = [...group.used.keys()].sort(compare);
		out.push(`### ${group.id}: ${names.join(", ")}\n\n`);
		out.push(fenced(group.text), "\n");
	}
	return { text: out.join(""), crates };
}

// The first licence file in a package directory, by the names npm packages use.
function licenseFile(dir) {
	if (!existsSync(dir)) {
		return null;
	}
	const names = readdirSync(dir).filter((name) => /^(licen[cs]e|copying|unlicense)([.-][A-Za-z0-9]+)?$/i.test(name));
	names.sort(compare);
	return names.length > 0 ? join(dir, names[0]) : null;
}

function renderWeb(web, accepted) {
	const packages = [];
	for (const [expression, list] of Object.entries(web)) {
		if (!accepts(expression, accepted)) {
			fail(`web licence ${expression} (${list.map((p) => p.name).join(", ")}) is not on the accepted list`);
		}
		for (const pkg of list) {
			pkg.versions.forEach((version, index) => {
				packages.push({ name: pkg.name, version, expression, dir: pkg.paths[index] ?? pkg.paths[0] });
			});
		}
	}
	if (packages.length === 0) {
		fail("the pnpm listing holds no production packages");
	}
	const counts = new Map();
	for (const pkg of packages) {
		counts.set(pkg.expression, (counts.get(pkg.expression) ?? 0) + 1);
	}
	const out = [`## Web application\n\n${packages.length} production packages bundled into the web application.\n\n`];
	out.push("| Licence | Packages |\n|---|---|\n");
	for (const expression of [...counts.keys()].sort(compare)) {
		out.push(`| ${expression} | ${counts.get(expression)} |\n`);
	}
	out.push("\n");
	const groups = new Map();
	for (const pkg of packages) {
		const file = licenseFile(pkg.dir);
		const text = file ? normalize(readFileSync(file, "utf8")) : "";
		const key = `${pkg.expression}\n${text}`;
		if (!groups.has(key)) {
			groups.set(key, { expression: pkg.expression, text, used: [] });
		}
		groups.get(key).used.push(`${pkg.name} ${pkg.version}`);
	}
	const sorted = [...groups.values()].sort((a, b) => compare(a.expression, b.expression) || compare(a.used.sort(compare)[0], b.used.sort(compare)[0]));
	for (const group of sorted) {
		group.used.sort(compare);
		out.push(`### ${group.expression}: ${group.used.join(", ")}\n\n`);
		if (group.text) {
			out.push(fenced(group.text), "\n");
		} else {
			out.push(`These packages ship no licence file; they declare the licence ${group.expression} in their package metadata.\n\n`);
		}
	}
	return { text: out.join(""), packages: packages.length };
}

// Data that is compiled into the server, listed by hand in policy.json with its licence text.
function renderData(data, accepted, dir) {
	const out = ["## Bundled data\n\n"];
	for (const item of data) {
		const file = join(dir, item.text);
		if (!accepts(item.license, accepted) || !existsSync(file)) {
			fail(`the data entry ${item.name} needs an accepted licence and its text`);
		}
		out.push(`### ${item.license}: ${item.name}\n\n${item.url}. ${item.use}\n\n`, fenced(normalize(readFileSync(file, "utf8"))), "\n");
	}
	return data.length > 0 ? out.join("") : "";
}

const { values } = parseArgs({
	options: {
		rust: { type: "string" },
		web: { type: "string" },
		about: { type: "string" },
		deny: { type: "string" },
		policy: { type: "string" },
		out: { type: "string" },
	},
});
for (const name of ["rust", "web", "about", "deny", "policy", "out"]) {
	if (!values[name]) {
		fail(`missing --${name}`);
	}
}

const aboutAccepted = tomlList(readFileSync(values.about, "utf8"), "accepted");
const denyText = readFileSync(values.deny, "utf8");
const denyAllowed = tomlList(denyText, "allow", denyText.indexOf("[licenses]"));
if (JSON.stringify([...aboutAccepted].sort(compare)) !== JSON.stringify([...denyAllowed].sort(compare))) {
	fail(`the accepted list of ${values.about} differs from the allow list of ${values.deny}`);
}
const policy = JSON.parse(readFileSync(values.policy, "utf8"));
const rustAccepted = new Set(aboutAccepted);
const webAccepted = new Set([...aboutAccepted, ...(policy.webExtra ?? [])]);

const rust = renderRust(JSON.parse(readFileSync(values.rust, "utf8")), rustAccepted);
const web = renderWeb(JSON.parse(readFileSync(values.web, "utf8")), webAccepted);

const data = renderData(policy.data ?? [], rustAccepted, dirname(values.policy));

const header = [
	"# Third-party licences\n\n",
	"Gameweaver is released under the MIT licence (see LICENSE). It bundles the third-party software below; ",
	"each section lists the licence texts and the components that use them. The inventory is generated from ",
	"Cargo.lock and web/pnpm-lock.yaml for every release.\n\n",
].join("");
writeFileSync(values.out, `${header}${rust.text}${web.text}${data}`.replace(/\s*$/, "\n"));
process.stdout.write(`render-licenses: ${rust.crates} crates, ${web.packages} web packages -> ${values.out}\n`);
