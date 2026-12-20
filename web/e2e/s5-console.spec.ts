import { expect, type Page, test } from "@playwright/test";
import { IDS, World } from "./fixtures/world";

function lines(from: number, count: number, label: string) {
	return Array.from({ length: count }, (_, index) => ({
		at: 1_700_000_000_000 + (from + index) * 1000,
		seq: from + index,
		stream: "stdout",
		text: `${label} ${from + index}`,
	}));
}

async function log(page: Page) {
	const region = page.getByRole("log", { name: "Survival console" });
	await expect(region).toBeVisible();
	return region;
}

test.describe("console", () => {
	test("scrolling up pauses following and Jump to latest resumes it", async ({ page }) => {
		const world = new World(page);
		world.consoleLines = lines(1, 120, "old");
		await world.install();
		await page.setViewportSize({ width: 1280, height: 800 });
		await page.goto(`/servers/${IDS.server}?tab=console`);
		const region = await log(page);
		await expect(region.getByText("old 120")).toBeVisible();
		await expect(page.getByText("Following latest output")).toBeAttached();
		await expect.poll(() => world.subscribed(`console:${IDS.server}`)).toBe(true);

		await region.evaluate((element) => {
			element.scrollTop = 0;
		});
		await expect(page.getByText(/^Paused\./)).toBeAttached();
		const before = await region.evaluate((element) => element.scrollTop);

		world.emit(`console:${IDS.server}`, {
			type: "console_lines",
			first_seq: 121,
			lines: lines(121, 5, "new").map(({ at, stream, text }) => ({ at, stream, text })),
		} as never);
		await expect(page.getByRole("button", { name: "Jump to latest (5 new)" })).toBeVisible();
		expect(await region.evaluate((element) => element.scrollTop)).toBe(before);

		await page.getByRole("button", { name: /^Jump to latest/ }).click();
		await expect(page.getByText("Following latest output")).toBeAttached();
		await expect(region.getByText("new 125")).toBeVisible();
		await expect(page.getByRole("button", { name: /^Jump to latest/ })).toHaveCount(0);
		expect(await region.evaluate((element) => element.scrollHeight - element.scrollTop - element.clientHeight)).toBeLessThanOrEqual(8);
	});

	test("a user with write permission sends a command", async ({ page }) => {
		const world = new World(page);
		await world.install();
		await page.goto(`/servers/${IDS.server}?tab=console`);
		await log(page);
		await page.getByLabel("Console command").fill("say hello");
		await page.getByRole("button", { name: "Send" }).click();
		await expect.poll(() => world.consoleInputs.length).toBe(1);
		expect(world.consoleInputs[0]).toMatchObject({ line: "say hello" });
	});

	test("a viewer without write permission cannot send input", async ({ page }) => {
		const world = new World(page, { admin: false, verbs: [] });
		world.ownerOfServers = false;
		world.server().owner_id = "someone-else";
		world.grantedVerbs = ["server.console.read"];
		await world.install();
		await page.goto(`/servers/${IDS.server}?tab=console`);
		await log(page);
		const input = page.getByLabel("Console command");
		await expect(input).toBeDisabled();
		await expect(page.getByText("You need the console write permission to send commands")).toBeVisible();
		await expect(page.getByRole("button", { name: "Send" })).toBeDisabled();
		expect(world.consoleInputs).toEqual([]);
	});
});
