import { readFileSync } from "node:fs";
import { join } from "node:path";
import { expect, type Page, test } from "@playwright/test";

const DATA_DIR = process.env.GW_SMOKE_DATA_DIR;
const USERNAME = "smoke-admin";
const EMAIL = "smoke-admin@example.test";
const DEEP_LINK = "/smoke/deep-link?tab=files";

// Generated per run so no credential-shaped literal lives in the repository
const PASSWORD = `${crypto.randomUUID()}-${crypto.randomUUID()}`;

function setupToken(): string {
	if (!DATA_DIR) {
		throw new Error("GW_SMOKE_DATA_DIR must point at the server data directory; run `just e2e-smoke`");
	}
	return readFileSync(join(DATA_DIR, "setup-token"), "utf8").trim();
}

async function signIn(page: Page, password: string): Promise<void> {
	await page.getByLabel("Username").fill(USERNAME);
	await page.getByLabel("Password", { exact: true }).fill(password);
	await page.getByRole("button", { name: "Sign in" }).click();
}

async function sessionUser(page: Page): Promise<{ status: number; username?: string }> {
	const response = await page.request.get("/api/v1/session");
	const body = response.ok() ? ((await response.json()) as { user: { username: string } }) : null;
	return { status: response.status(), ...(body ? { username: body.user.username } : {}) };
}

test("first run, sign-out and sign-in against the real server", async ({ page }) => {
	await test.step("setup creates the admin and signs them in", async () => {
		const token = setupToken();
		await page.goto("/login");
		await expect(page).toHaveURL(/\/setup$/);
		await expect(page.getByRole("heading", { name: "Set up Gameweaver", level: 1 })).toBeVisible();

		await page.getByLabel("Setup token").fill(token);
		await page.getByLabel("Admin username").fill(USERNAME);
		await page.getByLabel("Email").fill(EMAIL);
		await page.getByLabel("Password", { exact: true }).fill(PASSWORD);
		await page.getByRole("button", { name: "Create admin account" }).click();

		// The email step follows the account step; postponing it lands on the dashboard
		await page.getByRole("button", { name: "Do this later" }).click();
		await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
		expect(await sessionUser(page)).toEqual({ status: 200, username: USERNAME });
	});

	await test.step("setup is gone once it is complete", async () => {
		await page.goto("/setup");
		await expect(page.getByRole("heading", { name: "Page not found", level: 1 })).toBeVisible();
	});

	await test.step("log out", async () => {
		await page.goto("/");
		await page.getByRole("button", { name: `Account and settings for ${USERNAME}` }).click();
		await page.getByRole("button", { name: "Log out" }).click();
		await expect(page).toHaveURL(/\/login/);
		expect((await sessionUser(page)).status).toBe(401);
	});

	await test.step("a wrong password shows the generic message", async () => {
		await page.goto(DEEP_LINK);
		await expect(page).toHaveURL(/\/login\?return_to=/);
		await signIn(page, `${PASSWORD}-wrong`);
		await expect(page.getByRole("alert")).toHaveText("Sign-in failed. Check your username and password.");
		expect((await sessionUser(page)).status).toBe(401);
	});

	await test.step("signing in returns to the deep link", async () => {
		await signIn(page, PASSWORD);
		await expect(page).toHaveURL(new RegExp(`${DEEP_LINK.replace("?", "\\?")}$`));
		expect(await sessionUser(page)).toEqual({ status: 200, username: USERNAME });
	});
});
