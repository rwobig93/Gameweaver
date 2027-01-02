import { fakeSession } from "@/test/session";
import { NAV_ITEMS, type NavItem, visibleNavItems } from "./nav";

describe("visibleNavItems", () => {
	it("hides gated entries without the verb", () => {
		expect(visibleNavItems(fakeSession().permissions).map((item) => item.id)).toEqual(["dashboard", "servers", "activity"]);
	});

	it("shows an entry whose verb is held and every entry to admins", () => {
		expect(visibleNavItems(fakeSession({ verbs: ["settings.manage"] }).permissions).map((item) => item.id)).toEqual([
			"dashboard",
			"admin",
			"servers",
			"activity",
		]);
		expect(visibleNavItems(fakeSession({ verbs: ["user.manage"] }).permissions).map((item) => item.id)).toEqual([
			"dashboard",
			"servers",
			"users",
			"activity",
		]);
		expect(visibleNavItems(fakeSession({ verbs: ["audit.read"] }).permissions).map((item) => item.id)).toEqual([
			"dashboard",
			"servers",
			"audit",
			"activity",
		]);
		expect(visibleNavItems(fakeSession({ verbs: ["jobs.manage"] }).permissions).map((item) => item.id)).toEqual([
			"dashboard",
			"servers",
			"jobs",
			"activity",
		]);
		expect(visibleNavItems(fakeSession({ admin: true }).permissions)).toHaveLength(NAV_ITEMS.length);
	});

	it("filters a supplied list", () => {
		const items = [{ id: "x", verb: "server.read" }] as NavItem[];
		expect(visibleNavItems(fakeSession().permissions, items)).toEqual([]);
	});
});
