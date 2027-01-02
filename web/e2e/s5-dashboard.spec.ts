import { expect, test } from "@playwright/test";
import { IDS, World } from "./fixtures/world";

test.describe("dashboard", () => {
	test("a crashed server reaches the attention list within 2 seconds", async ({ page }) => {
		const world = new World(page);
		await world.install();
		await page.goto("/");
		await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
		await expect(page.getByRole("status").filter({ hasText: "Nothing needs attention" })).toBeVisible();
		await expect.poll(() => world.subscribed(`server:${IDS.server}`), { timeout: 5_000 }).toBe(true);

		world.crash();
		const attention = page.getByRole("list", { name: "Needs attention" });
		await expect(attention.getByText("Survival", { exact: true }).first()).toBeVisible({ timeout: 2_000 });
		await expect(attention.getByRole("button", { name: "Restart Survival" })).toBeVisible();
		expect(world.unhandled).toEqual([]);
	});

	test("the titles of issues with different statuses start at one position", async ({ page }) => {
		const world = new World(page);
		const issue = { at: null, entity_id: IDS.server, entity_kind: "server", kind: "server_crashed", name: "Survival", reason: "crash", status: "crashed" };
		world.route("GET", /^\/dashboard\/summary$/, () => ({
			json: {
				attention: [issue, { ...issue, entity_id: IDS.host, entity_kind: "host", kind: "host_offline", name: "Alpha", status: "offline" }],
				failed_activities_24h: 0,
				hosts: { offline: 1, online: 0, total: 1, update_available: 0 },
				running_activities: 0,
				servers: { crashed: 1, running: 0, stopped: 0, total: 1, updating: 0 },
			},
		}));
		await world.install();
		await page.goto("/");
		const rows = page.getByRole("list", { name: "Needs attention" }).getByRole("listitem");
		await expect(rows).toHaveCount(2);
		const left = async (row: number, name: string) => (await rows.nth(row).getByText(name, { exact: true }).first().boundingBox())?.x;
		for (const width of [1440, 390]) {
			await page.setViewportSize({ width, height: 900 });
			expect(await left(0, "Survival")).toBe(await left(1, "Alpha"));
		}
	});
});
