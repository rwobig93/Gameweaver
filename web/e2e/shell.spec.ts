import { expect, type Page, test } from "@playwright/test";

const SESSION = {
	banners: { top: null, bottom: null },
	csrf: { header: "x-gw-csrf", value: "1" },
	insecure_cookie: false,
	permissions: { admin: true, roles: [{ id: "r1", name: "Admin" }], verbs: [] },
	session: {
		absolute_expiry: "2030-01-01T00:00:00Z",
		created_at: "2029-01-01T00:00:00Z",
		mfa_enrollment_required: false,
		mfa_satisfied: true,
		mfa_verified_at: null,
	},
	setup: { smtp_required: false, proxy_misconfigured: false },
	user: { display_name: "Ada Lovelace", email: "ada@example.test", email_verified: true, id: "u1", kind: "user", username: "ada" },
};

async function signedIn(page: Page, signedInNow = true): Promise<void> {
	await page.route("**/api/v1/session", (route) =>
		signedInNow ? route.fulfill({ json: SESSION }) : route.fulfill({ status: 401, json: { code: "unauthorized", message: "Sign in", request_id: "r1" } }),
	);
}

test.describe("app shell", () => {
	test("the skip link is the first tab stop", async ({ page }) => {
		await signedIn(page);
		await page.goto("/");
		await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
		await page.keyboard.press("Tab");
		await expect(page.getByRole("link", { name: "Skip to main content" })).toBeFocused();
		await page.keyboard.press("Enter");
		await expect(page.locator("#main-content")).toBeFocused();
	});

	test("navigation updates the title and focuses the heading", async ({ page }) => {
		await signedIn(page);
		await page.goto("/");
		await expect(page).toHaveTitle("Dashboard - Gameweaver");
		await page.route("**/api/v1/notifications?**", (route) => route.fulfill({ json: { items: [], next_before: null, unread: 0 } }));
		await page.getByRole("button", { name: "Notifications", exact: true }).click();
		await expect(page.getByRole("heading", { name: "Notifications", level: 1 })).toBeFocused();
		await expect(page).toHaveTitle("Notifications - Gameweaver");
	});

	test("the mini navigation keeps its expanded state across reloads", async ({ page }) => {
		await signedIn(page);
		await page.setViewportSize({ width: 1280, height: 800 });
		await page.goto("/");
		await page.getByRole("button", { name: "Expand navigation" }).click();
		await page.reload();
		await expect(page.getByRole("button", { name: "Collapse navigation" })).toHaveAttribute("aria-expanded", "true");
		expect(await page.locator("nav[aria-label='Main']").evaluate((element) => element.getBoundingClientRect().width)).toBeGreaterThan(150);
	});

	test("the navigation rail stays in view while the page scrolls and scrolls itself on a short window", async ({ page }) => {
		await signedIn(page);
		await page.setViewportSize({ width: 1280, height: 300 });
		await page.goto("/");
		const rail = page.getByRole("navigation", { name: "Main" });
		await expect(rail).toBeVisible();
		// Taller than the window, whatever the page holds
		await page.locator("#main-content").evaluate((main) => {
			(main as HTMLElement).style.minHeight = "2000px";
		});
		await page.mouse.wheel(0, 1500);
		await expect.poll(() => page.evaluate(() => window.scrollY)).toBeGreaterThan(1000);
		const box = await rail.boundingBox();
		expect(box?.y).toBe(48);
		expect(box?.height).toBe(252);
		const last = rail.getByRole("link").last();
		await last.focus();
		await expect(last).toBeInViewport({ ratio: 1 });
		expect(await rail.evaluate((element) => element.scrollTop)).toBeGreaterThan(0);
	});

	test("the overlay navigation opens and closes with the keyboard at 375px", async ({ page }) => {
		await signedIn(page);
		await page.setViewportSize({ width: 375, height: 700 });
		await page.goto("/");
		const opener = page.getByRole("button", { name: "Open navigation" });
		await opener.focus();
		await page.keyboard.press("Enter");
		const drawer = page.getByRole("dialog", { name: "Navigation" });
		await expect(drawer).toBeVisible();
		await expect(drawer.getByRole("link", { name: "Dashboard" })).toBeVisible();
		await page.keyboard.press("Escape");
		await expect(drawer).toBeHidden();
		await expect(opener).toBeFocused();
		await expect(page.getByRole("navigation", { name: "Primary" })).toBeVisible();
	});

	test("has no horizontal scroll at 320px", async ({ page }) => {
		await signedIn(page);
		await page.setViewportSize({ width: 320, height: 640 });
		await page.goto("/");
		await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
		const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
		expect(overflow).toBeLessThanOrEqual(0);
	});

	test("an anonymous deep link goes to sign-in and returns afterward", async ({ page }) => {
		let authenticated = false;
		await page.route("**/api/v1/session", (route) =>
			authenticated
				? route.fulfill({ json: SESSION })
				: route.fulfill({ status: 401, json: { code: "unauthorized", message: "Sign in", request_id: "r1" } }),
		);
		await page.goto("/servers");
		await expect(page).toHaveURL(/\/login\?return_to=%2Fservers(%3F|$)/);
		await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
		authenticated = true;
		await page.goto(new URL(page.url()).searchParams.get("return_to") ?? "/");
		await expect(page).toHaveURL(/\/servers(\?|$)/);
		await expect(page.getByRole("navigation", { name: "Main" })).toBeVisible();
	});

	test("a missing route chunk reloads once and then shows an error", async ({ page }) => {
		await signedIn(page);
		let attempts = 0;
		await page.route(/tsr-split/, (route) => {
			attempts += 1;
			return route.abort();
		});
		await page.goto("/");
		await expect(page.getByRole("alert")).toContainText("could not be loaded");
		expect(attempts).toBeGreaterThan(0);
		const loads = attempts;
		await page.waitForTimeout(1500);
		expect(attempts).toBe(loads);
		expect(await page.evaluate(() => Object.keys(window.sessionStorage).filter((key) => key.startsWith("gw.chunk-reload.")).length)).toBe(1);
	});

	test("the style preview route exists in development", async ({ page }) => {
		await page.goto("/__style");
		await expect(page.getByRole("heading", { name: "Style preview" })).toBeVisible();
	});
});
