import { expect, test } from "@playwright/test";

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
