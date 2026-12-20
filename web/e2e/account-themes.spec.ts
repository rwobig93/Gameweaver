import { expect, type Page, test } from "@playwright/test";

const SESSION = {
	banners: { top: null, bottom: null },
	csrf: { header: "x-gw-csrf", value: "1" },
	insecure_cookie: false,
	permissions: { admin: false, roles: [{ id: "r1", name: "User" }], verbs: [] },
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

const STORED = {
	theme: null as string | null,
	gamer_mode: false,
	motion: "system",
	drawer_open: false,
	density: "comfortable",
	timezone: null,
	custom_themes: [null, null, null],
	avatar_etag: null,
};

/** An account whose preferences live in the test, so a fresh browser context sees what an earlier one saved. */
async function account(page: Page, stored: typeof STORED): Promise<void> {
	await page.route("**/api/v1/session", (route) => route.fulfill({ json: SESSION }));
	await page.route("**/api/v1/me/preferences", async (route) => {
		if (route.request().method() === "PATCH") {
			Object.assign(stored, route.request().postDataJSON());
		}
		await route.fulfill({ json: stored });
	});
}

test.describe("account themes", () => {
	test("switching the theme applies at once and persists in a new session", async ({ browser }) => {
		const stored = { ...STORED };
		const first = await browser.newContext();
		const page = await first.newPage();
		await account(page, stored);
		await page.goto("/account/themes");
		await expect(page.getByRole("heading", { name: "Themes", level: 1 })).toBeVisible();

		const saved = page.waitForRequest((request) => request.method() === "PATCH" && request.url().includes("/api/v1/me/preferences"));
		await page.getByRole("button", { name: "Hackerman" }).click();
		await expect(page.locator("html")).toHaveAttribute("data-theme", "hackerman");
		expect((await saved).postDataJSON()).toMatchObject({ theme: "hackerman" });
		await expect.poll(() => stored.theme).toBe("hackerman");
		await first.close();

		const second = await browser.newContext();
		const fresh = await second.newPage();
		await account(fresh, stored);
		await fresh.goto("/account/themes");
		await expect(fresh.locator("html")).toHaveAttribute("data-theme", "hackerman");
		await second.close();
	});

	test("a colour that is not #RRGGBB blocks saving", async ({ page }) => {
		await account(page, { ...STORED });
		await page.goto("/account/themes");
		await page.getByRole("button", { name: /^Slot 1/ }).click();
		await page.getByRole("button", { name: "Create theme" }).click();
		await page.getByLabel("Primary colour", { exact: true }).fill("red;}");
		await expect(page.getByText("Use #RRGGBB")).toBeVisible();
		await expect(page.getByRole("button", { name: "Save themes" })).toBeDisabled();
	});
});
