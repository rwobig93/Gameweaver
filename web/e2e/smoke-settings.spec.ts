import { type Browser, type BrowserContext, expect, type Page, test } from "@playwright/test";
import { createPerson, roleId, SmokeApi, SmtpStub, verifySmtp } from "./fixtures/smoke";

const MIB = 1024 * 1024;

test.describe.configure({ mode: "serial" });

test.describe("admin settings against the real server", () => {
	let admin: SmokeApi;
	let stub: SmtpStub;
	let member: SmokeApi;
	const contexts: BrowserContext[] = [];

	/** A page that is already signed in as the given client. */
	async function pageFor(browser: Browser, api: SmokeApi): Promise<Page> {
		const context = await api.browserContext(browser);
		contexts.push(context);
		return context.newPage();
	}

	/** The sections of the settings page are closed at first. */
	async function openSettings(page: Page): Promise<void> {
		await page.goto("/admin/settings");
		await page.getByRole("button", { name: "Expand all" }).click();
	}

	test.beforeAll(async () => {
		admin = await SmokeApi.admin();
		stub = new SmtpStub();
		await verifySmtp(admin, await stub.start());
		const person = await createPerson(admin, stub, "settings-member", [await roleId(admin, "User")]);
		member = await SmokeApi.signIn(person.username, person.password);
	});

	test.afterEach(async () => {
		await Promise.all(contexts.splice(0).map((context) => context.close()));
	});

	test.afterAll(async () => {
		await admin.dispose();
		await member.dispose();
		await stub.stop();
	});

	test("an environment-forced setting is disabled with the reason", async ({ browser }) => {
		const page = await pageFor(browser, admin);
		await openSettings(page);
		const field = page.getByRole("spinbutton", { name: "Finished activity history (days)" });
		await expect(field).toBeDisabled();
		await expect(field).toHaveValue("45");
		await expect(page.getByText(/Read-only:/).first()).toBeVisible();
	});

	test("files.max_upload_bytes persists and the upload validation follows it", async ({ browser }) => {
		const page = await pageFor(browser, admin);
		await openSettings(page);
		const field = page.getByRole("spinbutton", { name: "Largest upload (bytes)" });
		await field.fill("5");
		await page.getByRole("button", { name: "Save changes" }).click();
		await expect(page.getByRole("alert").first()).toBeVisible();
		const refused = await admin.call<{ groups: Array<{ settings: Array<{ key: string; value: unknown }> }> }>("GET", "/api/v1/settings");
		const stored = (key: string) => refused.body.groups.flatMap((group) => group.settings).find((entry) => entry.key === key)?.value;
		expect(stored("files.max_upload_bytes")).not.toBe(5);

		await field.fill(String(MIB));
		await page.getByRole("button", { name: "Save changes" }).click();
		await expect(page.getByText("Settings saved", { exact: true })).toBeVisible();
		await page.reload();
		await expect(page.getByRole("spinbutton", { name: "Largest upload (bytes)" })).toHaveValue(String(MIB));

		const created = await admin.call<{ id: string }>("POST", "/api/v1/games", { name: "Upload cap", source_kind: "manual", supports_linux: true });
		expect(created.status, JSON.stringify(created.body)).toBe(201);
		const tooBig = await admin.upload(`/api/v1/games/${created.body.id}/files`, { version: "1.0" }, { name: "big.bin", buffer: Buffer.alloc(2 * MIB, 1) });
		expect(tooBig.status, JSON.stringify(tooBig.body)).toBe(413);
		const fits = await admin.upload(`/api/v1/games/${created.body.id}/files`, { version: "1.0" }, { name: "small.bin", buffer: Buffer.alloc(1024, 1) });
		expect(fits.status, JSON.stringify(fits.body)).toBe(201);
	});

	test("a banner with an img onerror is shown as inert text", async ({ browser }) => {
		const saved = await admin.call("PATCH", "/api/v1/settings", {
			"ui.banner_top": { enabled: true, level: "warning", markdown: 'Maintenance <img src=x onerror="window.__pwned=1"> tonight' },
		});
		expect(saved.status, JSON.stringify(saved.body)).toBe(200);
		const page = await pageFor(browser, member);
		await page.goto("/");
		const banner = page.getByRole("region", { name: "Announcement" });
		await expect(banner).toContainText("Maintenance");
		await expect(banner.locator("img")).toHaveCount(0);
		await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
		expect(await page.evaluate(() => (window as unknown as { __pwned?: number }).__pwned)).toBeUndefined();
		await admin.call("PATCH", "/api/v1/settings", { "ui.banner_top": { enabled: false, level: "info", markdown: "" } });
	});

	test("SSO-only shows the lockout warning and changes nothing until confirmed", async ({ browser }) => {
		const page = await pageFor(browser, admin);
		await openSettings(page);
		const zone = page.getByRole("region", { name: "Danger zone" });
		await zone.getByRole("switch", { name: "Sign in with a provider only" }).click();
		await zone.getByRole("button", { name: "Apply danger zone changes" }).click();
		const dialog = page.getByRole("alertdialog");
		await expect(dialog).toContainText("/login?local=1");
		await expect(dialog.getByRole("alert")).toContainText("Turning on SSO-only hides the local sign-in form");
		await dialog.getByRole("button", { name: "Cancel" }).click();
		const listing = await admin.call<{ groups: Array<{ settings: Array<{ key: string; value: unknown }> }> }>("GET", "/api/v1/settings");
		expect(listing.body.groups.flatMap((group) => group.settings).find((entry) => entry.key === "auth.sso_only")?.value).toBe(false);
	});

	test("the proxy banner shows for an admin and not for a member", async ({ browser }) => {
		// A forwarding header from a peer that is not a trusted proxy raises the flag; a password reset request reads the client address without spending a sign-in attempt
		const proxied = await SmokeApi.anonymous({ "x-forwarded-for": "203.0.113.9", "content-type": "application/json" });
		await proxied.call("POST", "/api/v1/auth/forgot", { email: "nobody@example.test" });
		await proxied.dispose();

		const page = await pageFor(browser, admin);
		await page.goto("/");
		await expect(page.getByRole("region", { name: "Reverse proxy" })).toBeVisible();

		const memberPage = await pageFor(browser, member);
		await memberPage.goto("/");
		await expect(memberPage.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
		await expect(memberPage.getByRole("region", { name: "Reverse proxy" })).toHaveCount(0);
	});
});
