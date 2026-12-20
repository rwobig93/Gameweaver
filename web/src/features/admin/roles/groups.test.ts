import type { CatalogVerb } from "./api";
import { groupVerbs } from "./groups";

const verb = (name: string, group: string): CatalogVerb => ({ verb: name, group, description: name, scopes: [] });

describe("groupVerbs", () => {
	it("groups by area in first-seen order", () => {
		const groups = groupVerbs([verb("a.one", "A"), verb("b.one", "B"), verb("a.two", "A")]);
		expect(groups.map((g) => [g.name, g.verbs.map((v) => v.verb)])).toEqual([
			["A", ["a.one", "a.two"]],
			["B", ["b.one"]],
		]);
	});
});
