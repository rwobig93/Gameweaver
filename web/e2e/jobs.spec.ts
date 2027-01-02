import { expect, test } from "@playwright/test";
import { IDS, World } from "./fixtures/world";

const AT = "2026-12-01T10:00:05Z";

test.describe("jobs", () => {
	test("a run moves on, loses nothing and ends", async ({ page }) => {
		const world = new World(page);
		await world.install();
		await page.goto("/admin/jobs");
		await expect(page.getByRole("progressbar", { name: "Progress of Steam sync" })).toHaveAttribute("value", "30");
		await page
			.getByRole("table", { name: "Jobs" })
			.getByRole("row", { name: /Steam sync/ })
			.locator(`a[href$="${IDS.run}"]`)
			.click();

		await expect(page.getByRole("heading", { level: 1, name: "Steam sync run" })).toBeVisible();
		const log = page.getByRole("log", { name: "Job log" });
		await expect(log).toContainText("Reading the server list");
		await expect.poll(() => world.subscribed(`job:${IDS.run}`)).toBe(true);

		// The second line never arrives live, so the page has to read it
		world.runLines.push({ seq: 2, at: AT, level: "warning", text: "Skipped one server" }, { seq: 3, at: AT, level: "info", text: "Done reading" });
		world.emit(`job:${IDS.run}`, { type: "job_log", lines: world.runLines.slice(2) });
		await expect(log).toContainText("Warning: Skipped one server");
		await expect(log).toContainText("Done reading");

		const run = world.makeRun("steam.sync");
		Object.assign(run, { outcome: "success", done: 120, finished_at: AT, message: "added 3 games", log_lines: 3 });
		world.runs = [run];
		world.emit(`job:${IDS.run}`, {
			type: "job_run",
			run: {
				run_id: run.id,
				job: run.job,
				outcome: "success",
				stage: run.stage,
				done: 120,
				total: 120,
				message: run.message,
				counters: run.counters,
				log_lines: 3,
				log_dropped: 0,
				at: AT,
			},
		});
		await expect(page.getByText("added 3 games")).toBeVisible();
		await expect(page.getByRole("progressbar")).toHaveCount(0);
		await expect(page.getByRole("button", { name: "Cancel run" })).toHaveCount(0);
		expect(world.unhandled).toEqual([]);
	});

	test("the Steam sync button leads someone who only manages games to the run", async ({ page }) => {
		const world = new World(page, { admin: false, verbs: ["game.view", "game.manage"] });
		world.games = [{ ...world.makeGame("Valheim"), source_kind: "steam", steam_server_app_id: 896660 }];
		world.route("GET", /^\/games\/[^/]+\/versions$/, () => ({ json: [] }));
		world.route("GET", /^\/me\/currency\/games\/[^/]+$|^\/games\/[^/]+\/cost$/, () => ({ status: 404, json: world.error("not_found", "off") }));
		world.route("POST", /^\/catalog\/steam\/sync$/, () => ({ status: 202, json: { status: "started", run_id: IDS.run } }));
		await world.install();
		await page.goto(`/games/${IDS.game}`);
		await page.getByRole("button", { name: "Sync Steam catalog" }).click();
		await expect(page).toHaveURL(new RegExp(`/admin/jobs/runs/${IDS.run}$`));
		await expect(page.getByRole("progressbar", { name: "Progress of Steam sync" })).toBeVisible();
		await expect(page.getByRole("button", { name: "Cancel run" })).toHaveCount(0);
		await expect(page.getByRole("link", { name: "All runs" })).toHaveCount(0);
	});
});
