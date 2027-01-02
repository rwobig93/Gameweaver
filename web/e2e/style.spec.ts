import { expect, type Page, test } from "@playwright/test";
import { applyTheme, type ThemeChoice } from "./fixtures/appearance";
import { World } from "./fixtures/world";

// Headless Chromium hides scrollbars unless told otherwise, and the shifts under test only happen beside a real one
test.use({ launchOptions: { ignoreDefaultArgs: ["--hide-scrollbars"] } });

/** Where the dot field and the page column sit; `main` grows downward, so only its horizontal place counts. */
async function placement(page: Page) {
	return page.evaluate(() => {
		const field = document.querySelector(".background-perlin-noise") as HTMLElement;
		const box = field.getBoundingClientRect();
		const column = (document.querySelector("main") as HTMLElement).getBoundingClientRect();
		return {
			field: { x: box.x, y: box.y, width: box.width, height: box.height, mask: getComputedStyle(field).maskPosition },
			column: { x: column.x, width: column.width },
		};
	});
}

test.describe("background", () => {
	test("neither the field nor the page column moves when the page grows or a dialog opens", async ({ page }) => {
		await page.setViewportSize({ width: 1280, height: 900 });
		await page.emulateMedia({ reducedMotion: "reduce" });
		await new World(page).install();
		await page.goto("/hosts");
		const trigger = page.getByRole("button", { name: "Add host" }).first();
		await expect(trigger).toBeVisible();
		expect(await page.evaluate(() => document.documentElement.scrollHeight <= window.innerHeight)).toBe(true);
		const before = await placement(page);

		await page.evaluate(() => {
			const lines = Array.from({ length: 200 }, () => document.createElement("br"));
			document.querySelector("main")?.append(...lines);
		});
		// Fails when the browser hides scrollbars, which would let every comparison below pass
		expect(await page.evaluate(() => window.innerWidth - document.documentElement.clientWidth)).toBeGreaterThan(0);
		expect(await placement(page)).toEqual(before);

		await trigger.click();
		await expect(page.getByRole("dialog")).toBeVisible();
		await expect(page.locator("body")).toHaveAttribute("data-scroll-locked", /.+/);
		expect(await placement(page)).toEqual(before);
	});

	const OPACITY: [ThemeChoice, string][] = [
		["dark", "1"],
		["darker", "1"],
		["hackerman", "1"],
		["bright", "0.6"],
		["light-custom", "0.6"],
	];

	for (const [theme, opacity] of OPACITY) {
		test(`draws the field at opacity ${opacity} in the ${theme} theme`, async ({ page }) => {
			const world = new World(page);
			await applyTheme(page, world, theme);
			await world.install();
			await page.goto("/");
			await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
			await expect(page.locator(".background-perlin-noise")).toHaveCSS("opacity", opacity);
		});
	}
});

const INFINITE = "document.getAnimations().filter((a) => a.effect?.getComputedTiming().iterations === Infinity && a.playState === 'running').length";

test.describe("style preview", () => {
	test("animates the background and effects with full motion", async ({ page }) => {
		await page.emulateMedia({ reducedMotion: "no-preference" });
		await page.goto("/__style");
		await expect(page.getByRole("heading", { name: "Style preview" })).toBeVisible();
		expect(await page.evaluate(INFINITE)).toBeGreaterThan(0);
	});

	test("runs no infinite animation under OS reduced motion", async ({ page }) => {
		await page.emulateMedia({ reducedMotion: "reduce" });
		await page.goto("/__style");
		await expect(page.getByRole("heading", { name: "Style preview" })).toBeVisible();
		expect(await page.evaluate(INFINITE)).toBe(0);
	});

	test("runs no infinite animation when the in-app toggle is reduced", async ({ page }) => {
		await page.emulateMedia({ reducedMotion: "no-preference" });
		await page.goto("/__style");
		await page.getByRole("button", { name: "Motion: reduced" }).click();
		expect(await page.evaluate(INFINITE)).toBe(0);
	});

	test("reports no CSP violations and no inline style attributes", async ({ page }) => {
		const violations: string[] = [];
		await page.addInitScript(() => {
			document.addEventListener("securitypolicyviolation", (event) => {
				(window as unknown as { __csp: string[] }).__csp = [...((window as unknown as { __csp?: string[] }).__csp ?? []), event.violatedDirective];
			});
		});
		await page.goto("/__style");
		await expect(page.getByRole("heading", { name: "Style preview" })).toBeVisible();
		await page.getByRole("button", { name: "Gamer mode" }).click();
		violations.push(...((await page.evaluate(() => (window as unknown as { __csp?: string[] }).__csp)) ?? []));
		expect(violations).toEqual([]);
		expect(await page.locator("[style]").count()).toBe(0);
	});
});
