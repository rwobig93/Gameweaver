import { expect, test } from "@playwright/test";
import { IDS, World } from "./fixtures/world";

const CONFIG = {
	game_id: IDS.game,
	issues: [],
	resolved: {
		resources: [
			{
				key: "settings",
				kind: "properties",
				content: "key_value",
				path_linux: "server.properties",
				provenance: "game_default",
				items: Array.from({ length: 24 }, (_, index) => ({
					item: { key: `option-${index}`, value: String(index), category: "", path: "" },
					provenance: "game_default",
				})),
			},
		],
		launch: [],
	},
	server_id: IDS.server,
	shared_profile_id: null,
};

test.describe("server detail", () => {
	test("the selected tab survives a reload", async ({ page }) => {
		const world = new World(page);
		await world.install();
		await page.goto(`/servers/${IDS.server}`);
		await expect(page.getByRole("heading", { name: "Survival", level: 1 })).toBeVisible();
		await page.getByRole("tab", { name: "Schedules" }).click();
		await expect(page).toHaveURL(/tab=schedules/);
		await page.reload();
		await expect(page.getByRole("tab", { name: "Schedules" })).toHaveAttribute("aria-selected", "true");
		expect(world.unhandled).toEqual([]);
	});

	test("start goes through starting to running as the host reports it", async ({ page }) => {
		const world = new World(page);
		world.servers = [world.makeServer("Survival", "stopped")];
		await world.install();
		await page.goto(`/servers/${IDS.server}`);
		await page.getByRole("button", { name: "Start" }).click();
		await expect.poll(() => world.requests.some((request) => request.method === "POST" && request.path.endsWith("/start"))).toBe(true);
		await expect(
			page
				.getByRole("status")
				.filter({ hasText: /Starting/i })
				.first(),
		).toBeVisible();

		world.server().actual_state = "running";
		world.emit(`server:${IDS.server}`, {
			type: "server_state",
			state: "running",
			desired_state: "running",
			reason: "user",
			deleting: false,
			removed: false,
			at: new Date().toISOString(),
		});
		await expect(
			page
				.getByRole("status")
				.filter({ hasText: /Running/i })
				.first(),
		).toBeVisible();
		await expect(page.getByRole("button", { name: "Stop" })).toBeVisible();
	});

	test("the floating toolbar does not cover a focused field", async ({ page }) => {
		const world = new World(page);
		world.route("GET", /^\/servers\/[^/]+\/effective-config$/, () => ({ json: CONFIG }));
		await world.install();
		await page.setViewportSize({ width: 1280, height: 520 });
		await page.goto(`/servers/${IDS.server}?tab=config`);
		await page.getByRole("button", { name: "Edit" }).click();
		const fields = page.getByRole("tabpanel").locator("input:not([disabled]):not([type=hidden])");
		await expect(fields.nth(10)).toBeVisible();
		const last = fields.last();
		await last.focus();
		const toolbar = page.getByRole("toolbar", { name: "Server actions" });
		await expect
			.poll(async () => {
				const field = await last.boundingBox();
				const bar = await toolbar.boundingBox();
				return field && bar ? field.y >= bar.y + bar.height : false;
			})
			.toBe(true);
		const covered = await last.evaluate((element) => {
			const rect = element.getBoundingClientRect();
			return document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2) !== element;
		});
		expect(covered).toBe(false);
	});

	test("the page fits a 375px screen", async ({ page }) => {
		const world = new World(page);
		await world.install();
		await page.setViewportSize({ width: 375, height: 700 });
		await page.goto(`/servers/${IDS.server}`);
		await expect(page.getByRole("heading", { name: "Survival", level: 1 })).toBeVisible();
		await expect(page.getByRole("button", { name: "More server actions" })).toBeVisible();
		const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
		expect(overflow).toBeLessThanOrEqual(0);
	});

	test("controls the viewer lacks permission for are not rendered", async ({ page }) => {
		const world = new World(page, { admin: false, verbs: ["server.view"] });
		world.ownerOfServers = false;
		world.grantedVerbs = ["server.console.read"];
		world.server().owner_id = "someone-else";
		world.server().actual_state = "stopped";
		await world.install();
		await page.goto(`/servers/${IDS.server}`);
		await expect(page.getByRole("heading", { name: "Survival", level: 1 })).toBeVisible();
		await expect(page.getByRole("tab", { name: "Console" })).toBeVisible();
		for (const name of ["Start", "Stop", "Edit"]) {
			await expect(page.getByRole("button", { name, exact: true })).toHaveCount(0);
		}
		for (const name of ["Files", "Backups", "Permissions"]) {
			await expect(page.getByRole("tab", { name })).toHaveCount(0);
		}
		await page.getByRole("button", { name: "More server actions" }).click();
		const menu = page.getByRole("menu");
		// The favourite item is open to every viewer, so it shows the menu has rendered its items
		await expect(menu.getByRole("menuitem", { name: "Remove from favourites" })).toBeVisible();
		for (const name of ["Transfer ownership", "Delete server", "Kill process"]) {
			await expect(menu.getByRole("menuitem", { name })).toHaveCount(0);
		}
	});

	test("the server's menu offers the owner's actions to an admin", async ({ page }) => {
		const world = new World(page);
		await world.install();
		await page.goto(`/servers/${IDS.server}`);
		await page.getByRole("button", { name: "More server actions" }).click();
		for (const name of ["Transfer ownership", "Delete server", "Kill process"]) {
			await expect(page.getByRole("menuitem", { name })).toBeVisible();
		}
	});

	test("a failed helper step is shown as degraded", async ({ page }) => {
		const world = new World(page);
		world.server().degraded_steps = ["rcon-helper"];
		await world.install();
		await page.goto(`/servers/${IDS.server}`);
		await expect(page.getByText("Degraded: rcon-helper is not running")).toBeVisible();
	});
});
