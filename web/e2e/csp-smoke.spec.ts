import { expect, type Page, test } from "@playwright/test";
import { SERVER_POLICY } from "./csp/policy";

const CSP_URL = "http://127.0.0.1:4173/";

async function openPage(page: Page): Promise<() => Promise<string[]>> {
	await page.route(`${CSP_URL}**`, async (route) => {
		const response = await route.fetch();
		await route.fulfill({ response, headers: { ...response.headers(), "content-security-policy": SERVER_POLICY } });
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
	test("under the server policy Radix components and xterm.js raise no violations", async ({ page }) => {
		const violations = await openPage(page);
		await exerciseRadix(page);
		await exerciseTerminal(page);

		expect(await violations()).toEqual([]);
	});

	test("under the server policy inline style attributes are still refused", async ({ page }) => {
		const violations = await openPage(page);
		await page.evaluate(() => {
			const el = document.createElement("div");
			el.setAttribute("style", "color: red");
			document.body.append(el);
		});

		const blocked = await violations();
		expect(blocked.some((entry) => entry.startsWith("style-src-attr:"))).toBe(true);
	});
});
