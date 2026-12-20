import type { CatalogVerb } from "./api";

export interface VerbGroup {
	name: string;
	verbs: CatalogVerb[];
}

/** Groups the catalogue by its `group` field in first-seen order, so the checklist follows the server's ordering. */
export function groupVerbs(verbs: readonly CatalogVerb[]): VerbGroup[] {
	const groups = new Map<string, CatalogVerb[]>();
	for (const verb of verbs) {
		const list = groups.get(verb.group) ?? [];
		list.push(verb);
		groups.set(verb.group, list);
	}
	return [...groups].map(([name, list]) => ({ name, verbs: list }));
}
