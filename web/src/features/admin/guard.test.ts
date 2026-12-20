import { fakeSession } from "@/test/session";
import { visibleSections } from "./AdminNav";
import { mayUse, requireVerb } from "./guard";

describe("admin access", () => {
	it("lets an Admin into every section and others into the sections their verb opens", () => {
		const all = visibleSections(fakeSession({ admin: true }).permissions).map((s) => s.to);
		expect(all).toContain("/admin/security");
		expect(visibleSections(fakeSession({ verbs: ["user.manage"] }).permissions).map((s) => s.to)).toEqual(["/admin/users"]);
		expect(visibleSections(fakeSession().permissions)).toEqual([]);
	});

	it("keeps Admin-only sections from verb holders", () => {
		expect(mayUse(fakeSession({ verbs: ["settings.manage", "user.manage"] }).permissions, null)).toBe(false);
		expect(mayUse(fakeSession({ admin: true }).permissions, null)).toBe(true);
	});

	it("answers a missing verb with not found", () => {
		expect(() => requireVerb(fakeSession(), "user.manage")).toThrow();
		expect(() => requireVerb(fakeSession({ verbs: ["user.manage"] }), "user.manage")).not.toThrow();
		expect(() => requireVerb(fakeSession({ verbs: ["user.manage"] }), null)).toThrow();
	});
});
