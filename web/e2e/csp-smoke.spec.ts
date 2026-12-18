import { expect, type Page, test } from "@playwright/test";

const CSP_URL = "http://127.0.0.1:4173/";

/** The policy the server sends today (crates/gw-server/src/http/headers.rs), with `report-sample` so violations carry the blocked CSS. */
const SERVER_POLICY =
	"default-src 'none'; script-src 'self'; style-src 'self' 'report-sample'; img-src 'self' data:; font-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'; object-src 'none'";

/** Server policy plus inline `<style>` elements; inline style attributes stay blocked and `default-src 'none'` still stops CSS from loading anything off-site. */
const PROPOSED_POLICY = SERVER_POLICY.replace(
	"style-src 'self' 'report-sample';",
	"style-src 'self'; style-src-elem 'self' 'unsafe-inline'; style-src-attr 'none';",
);

async function openPage(page: Page, policy: string): Promise<() => Promise<string[]>> {
	await page.route(`${CSP_URL}**`, async (route) => {
		const response = await route.fetch();
		await route.fulfill({ response, headers: { ...response.headers(), "content-security-policy": policy } });
	});
	await page.addInitScript(() => {
		const seen: string[] = [];
		(window as unknown as { __csp: string[] }).__csp = seen;
		document.addEventListener("securitypolicyviolation", (event) => {
			seen.push(`${event.violatedDirective}: ${event.sample}`);
		});
	});
	await page.goto(CSP_URL);
	return () => page.evaluate(() => (window as unknown as { __csp: string[] }).__csp);
}

async function exerciseRadix(page: Page): Promise<void> {
	await page.getByRole("button", { name: "Open dialog" }).click();
	await expect(page.getByRole("dialog", { name: "Sample dialog" })).toBeVisible();
	await page.keyboard.press("Escape");

	await page.getByRole("button", { name: "Open popover" }).click();
	await expect(page.getByText("Popover content")).toBeVisible();
	await page.keyboard.press("Escape");

	await page.getByRole("button", { name: "Hover me" }).hover();
	await expect(page.getByRole("tooltip")).toBeVisible();

	await page.getByRole("combobox", { name: "Sample select" }).click();
	await expect(page.getByRole("option", { name: "Beta" })).toBeVisible();
	await page.keyboard.press("Escape");
}

async function exerciseTerminal(page: Page): Promise<void> {
	await expect(page.getByTestId("terminal").locator(".xterm")).toBeVisible();
	await expect(page.getByTestId("terminal")).toContainText("hello from xterm");
}

test.describe("CSP smoke", () => {
	test("under the current server policy only inline style elements are blocked", async ({ page }) => {
		const violations = await openPage(page, SERVER_POLICY);
		await exerciseRadix(page);
		await exerciseTerminal(page);

		const blocked = await violations();
		expect(blocked.length).toBeGreaterThan(0);
		const others = blocked.filter((entry) => !entry.startsWith("style-src-elem:"));
		expect(others, "only inline <style> elements may be blocked").toEqual([]);
	});

	test("under the proposed policy Radix components and xterm.js raise no violations", async ({ page }) => {
		const violations = await openPage(page, PROPOSED_POLICY);
		await exerciseRadix(page);
		await exerciseTerminal(page);

		expect(await violations()).toEqual([]);
	});
});
