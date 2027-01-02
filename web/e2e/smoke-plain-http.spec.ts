import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { expect, type Page, test } from "@playwright/test";

// A server reached by a host name over plain HTTP. Unlike localhost, such a page is not a secure context, so the browser
// has no `crypto.randomUUID` and no `navigator.clipboard`, and it drops `Secure` cookies.
const URL_NAMED = process.env.GW_SMOKE_NAMED_URL ?? "http://gameweaver.test:18081";
const DATA_DIR = process.env.GW_SMOKE_NAMED_DATA_DIR ?? "";
/** The same server under a name that `http.public_url` does not hold. */
const URL_OTHER = URL_NAMED.replace("//gameweaver.test", "//other.test");
const USERNAME = "plain-admin";
const PASSWORD = `${randomUUID()}-${randomUUID()}`;

test.use({ baseURL: URL_NAMED, launchOptions: { args: ["--host-resolver-rules=MAP gameweaver.test 127.0.0.1, MAP other.test 127.0.0.1"] } });

/** Collects what a broken page or a too narrow Content-Security-Policy would report. */
function watchErrors(page: Page): string[] {
	const errors: string[] = [];
	page.on("pageerror", (error) => errors.push(error.message));
	page.on("console", (message) => {
		if (message.text().includes("Content Security Policy")) {
			errors.push(message.text());
		}
	});
	return errors;
}

const hint = (page: Page) => page.getByRole("status").filter({ hasText: "http.public_url" });

test("setup, sign-in, a change, live updates and copy work over plain HTTP under a host name", async ({ page, context }) => {
	const errors = watchErrors(page);

	await test.step("another address than public_url is named on the setup page", async () => {
		await page.goto(`${URL_OTHER}/setup`);
		await expect(hint(page)).toContainText(`set http.public_url to ${URL_OTHER}`);
	});

	await test.step("setup works and signs the admin in", async () => {
		const response = await page.goto("/setup");
		expect(await page.evaluate(() => window.isSecureContext)).toBe(false);
		const csp = response?.headers()["content-security-policy"] ?? "";
		expect(csp).toContain(`connect-src 'self' ${URL_NAMED.replace("http:", "ws:")};`);
		expect(csp).not.toContain("upgrade-insecure-requests");
		await expect(page.getByLabel("Setup token")).toBeVisible();
		await expect(hint(page)).toHaveCount(0);
		await page.getByLabel("Setup token").fill(readFileSync(join(DATA_DIR, "setup-token"), "utf8").trim());
		await page.getByLabel("Admin username").fill(USERNAME);
		await page.getByLabel("Email").fill("plain-admin@example.test");
		await page.getByLabel("Password", { exact: true }).fill(PASSWORD);
		await page.getByRole("button", { name: "Create admin account" }).click();
		await page.getByRole("button", { name: "Do this later" }).click();
		await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
		const cookie = (await context.cookies()).find((entry) => entry.name === "gw_session");
		expect(cookie).toMatchObject({ domain: "gameweaver.test", httpOnly: true, secure: false, sameSite: "Lax" });
	});

	await test.step("sign-out and sign-in", async () => {
		await page.getByRole("button", { name: `Account and settings for ${USERNAME}` }).click();
		await page.getByRole("button", { name: "Log out" }).click();
		await expect(page).toHaveURL(/\/login/);
		await expect(hint(page)).toHaveCount(0);
		await page.getByLabel("Username").fill(USERNAME);
		await page.getByLabel("Password", { exact: true }).fill(PASSWORD);
		await page.getByRole("button", { name: "Sign in" }).click();
		await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
	});

	await test.step("a change in one tab reaches the other one over the socket", async () => {
		const other = await context.newPage();
		const otherErrors = watchErrors(other);
		await other.goto("/admin/security");
		const group = other.getByRole("list", { name: "Step-up groups" }).getByRole("switch").first();
		const before = await group.getAttribute("aria-checked");
		await group.click();
		await expect(group).toHaveAttribute("aria-checked", before === "true" ? "false" : "true");
		// Nothing in the first tab asks the server again: the toast can only come from the socket
		await expect(page.getByText("Security settings changed", { exact: true }).first()).toBeVisible();
		expect(otherErrors).toEqual([]);
		await other.close();
	});

	await test.step("the Add host command can be copied from its dialog", async () => {
		await page.goto("/hosts");
		await page.getByRole("button", { name: "Add host" }).first().click();
		const dialog = page.getByRole("dialog", { name: "Add host" });
		await dialog.getByRole("button", { name: "Create token" }).click();
		const button = dialog.getByRole("button", { name: /^Copy / }).first();
		const command = await button.locator("..").locator("code").textContent();
		expect(command).toBeTruthy();
		await button.click();
		await expect(dialog.getByRole("status").filter({ hasText: "Copied to clipboard" })).toHaveCount(1);
		await page.keyboard.press("Escape");
		await expect(dialog).toHaveCount(0);
		await page.evaluate(() => {
			const field = document.createElement("textarea");
			field.setAttribute("aria-label", "Paste target");
			document.body.append(field);
		});
		await page.getByLabel("Paste target").focus();
		await page.keyboard.press("ControlOrMeta+V");
		await expect(page.getByLabel("Paste target")).toHaveValue(command ?? "");
	});

	await test.step("another address than public_url is named on the sign-in page", async () => {
		await page.goto(`${URL_OTHER}/login`);
		await expect(hint(page)).toContainText(`set http.public_url to ${URL_OTHER}`);
	});

	expect(errors).toEqual([]);
});
