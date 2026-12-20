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
});
