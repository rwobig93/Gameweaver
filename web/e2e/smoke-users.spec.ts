import { type Browser, type BrowserContext, expect, type Page, test } from "@playwright/test";
import { createPerson, roleId, SmokeApi, SmtpStub, signInPage, totp, verifySmtp } from "./fixtures/smoke";

test.describe.configure({ mode: "serial" });

test.describe("users and sessions against the real server", () => {
	let admin: SmokeApi;
	let stub: SmtpStub;
	let userRole: string;
	const contexts: BrowserContext[] = [];

	/** A page that is already signed in as the given client. */
	async function pageFor(browser: Browser, api: SmokeApi): Promise<Page> {
		const context = await api.browserContext(browser);
		contexts.push(context);
		return context.newPage();
	}

	/** Turns two-factor on for the account a page is signed in as, through that page's own session. */
	async function enrollInPage(page: Page, password: string): Promise<string[]> {
		const headers = { "x-gw-csrf": "1", origin: new URL(page.url()).origin };
		const begun = await page.request.post("/api/v1/me/mfa/totp/begin", { data: { password }, headers });
		expect(begun.status()).toBe(200);
		const { secret } = (await begun.json()) as { secret: string };
		const confirmed = await page.request.post("/api/v1/me/mfa/totp/confirm", { data: { code: totp(secret) }, headers });
		expect(confirmed.status()).toBe(200);
		return ((await confirmed.json()) as { recovery_codes: string[] }).recovery_codes;
	}

	test.beforeAll(async () => {
		admin = await SmokeApi.admin();
		stub = new SmtpStub();
		await verifySmtp(admin, await stub.start());
		userRole = await roleId(admin, "User");
	});

	test.afterEach(async () => {
		await Promise.all(contexts.splice(0).map((context) => context.close()));
	});

	test.afterAll(async () => {
		await admin.dispose();
		await stub.stop();
	});

	test("an invited person accepts, gets a role and then sees only the navigation it permits", async ({ browser }) => {
		const page = await pageFor(browser, admin);
		await page.goto("/admin/users");
		await page.getByRole("button", { name: "Invite user" }).click();
		const dialog = page.getByRole("dialog", { name: "Invite a user" });
		await dialog.getByLabel("Email address").fill("invitee@example.test");
		await dialog.getByRole("button", { name: "Send invitation" }).click();
		await expect(page.getByText("Invitation sent", { exact: true })).toBeVisible();

		await expect.poll(() => stub.tokenFor("invitee@example.test", "/accept-invitation"), { timeout: 20_000 }).not.toBeNull();
		const token = stub.tokenFor("invitee@example.test", "/accept-invitation");
		const password = `${crypto.randomUUID()}-${crypto.randomUUID()}`;
		const guest = await browser.newContext();
		contexts.push(guest);
		const guestPage = await guest.newPage();
		await guestPage.goto(`/accept-invitation#token=${token}`);
		await guestPage.getByLabel("Username").fill("invitee");
		await guestPage.getByLabel("Password", { exact: true }).fill(password);
		await guestPage.getByRole("button", { name: "Create account" }).click();
		await expect(guestPage.getByRole("status").filter({ hasText: "Your account is ready" })).toBeVisible();

		await signInPage(guestPage, "invitee", password);
		await guestPage.goto("/");
		await expect(guestPage.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
		const nav = guestPage.getByRole("navigation", { name: "Main" });
		await expect(nav.getByRole("link", { name: "Users" })).toHaveCount(0);
		await expect(nav.getByRole("link", { name: "Audit" })).toHaveCount(0);
		await expect(nav.getByRole("link", { name: "Jobs" })).toHaveCount(0);

		const found = await admin.call<{ items: Array<{ id: string; username: string }> }>("GET", "/api/v1/users?q=invitee");
		const id = found.body.items.find((user) => user.username === "invitee")?.id ?? "";
		await page.goto(`/admin/users/${id}`);
		await page.getByRole("button", { name: "Expand all" }).click();
		const roles = page.getByRole("group", { name: /^Roles of/ });
		await roles.getByLabel("Operator").click();
		await expect(roles.getByLabel("Operator")).toBeChecked();
		await expect
			.poll(async () => (await admin.call<{ user: { roles: string[] } }>("GET", `/api/v1/users/${id}`)).body.user.roles.length)
			.toBeGreaterThan(0);

		await guestPage.reload();
		await expect(guestPage.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
		await expect(guestPage.getByRole("navigation", { name: "Main" }).getByRole("link", { name: "Users" })).toHaveCount(0);
		expect((await guestPage.request.get("/api/v1/users")).status()).toBe(403);
	});

	test("resetting MFA from the admin page signs the account out", async ({ browser }) => {
		const person = await createPerson(admin, stub, "mfa-reset", [userRole]);
		const page = await pageFor(browser, await SmokeApi.signIn(person.username, person.password));
		await page.goto("/");
		await enrollInPage(page, person.password);

		const adminPage = await pageFor(browser, admin);
		await adminPage.goto(`/admin/users/${person.id}`);
		await expect(adminPage.getByText("MFA enrolled")).toBeVisible();
		await adminPage.getByRole("button", { name: "Expand all" }).click();
		await adminPage.getByRole("button", { name: "Reset MFA" }).click();
		await adminPage.getByRole("alertdialog").getByRole("button", { name: "Reset MFA" }).click();
		await expect(adminPage.getByText("MFA enrolled")).toHaveCount(0);

		await expect.poll(async () => (await page.request.get("/api/v1/session")).status(), { timeout: 10_000 }).toBe(401);
		await page.goto("/");
		await expect(page).toHaveURL(/\/login/);
	});

	test("disabling an account closes its open socket and ends its session", async ({ browser }) => {
		const person = await createPerson(admin, stub, "to-disable", [userRole]);
		const page = await pageFor(browser, await SmokeApi.signIn(person.username, person.password));
		await page.goto("/");
		await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
		await page.evaluate(
			() =>
				new Promise<void>((resolve, reject) => {
					const socket = new WebSocket(`${location.protocol === "https:" ? "wss:" : "ws:"}//${location.host}/api/ws`);
					const state = window as unknown as { __closed?: number | null };
					state.__closed = null;
					socket.onopen = () => resolve();
					socket.onerror = () => reject(new Error("socket did not open"));
					socket.onclose = (event) => {
						state.__closed = event.code;
					};
				}),
		);

		const adminPage = await pageFor(browser, admin);
		await adminPage.goto(`/admin/users/${person.id}`);
		await adminPage.getByRole("button", { name: "Expand all" }).click();
		await adminPage.getByRole("button", { name: "Disable account" }).click();
		await adminPage.getByRole("alertdialog").getByRole("button", { name: "Disable" }).click();
		await expect(adminPage.getByRole("button", { name: "Enable account" })).toBeVisible();

		await expect.poll(() => page.evaluate(() => (window as unknown as { __closed?: number | null }).__closed ?? null), { timeout: 10_000 }).not.toBeNull();
		expect((await page.request.get("/api/v1/session")).status()).toBe(401);
	});

	test("the step-up toggles ask an MFA admin for a code and are hidden from non-admins", async ({ browser }) => {
		const boss = await createPerson(admin, stub, "mfa-boss", [await roleId(admin, "Admin")]);
		const plain = await createPerson(admin, stub, "plain-user", [userRole]);
		const page = await pageFor(browser, await SmokeApi.signIn(boss.username, boss.password));
		await page.goto("/");
		const recovery = await enrollInPage(page, boss.password);

		// The code was just verified, so the server would not ask yet and ten minutes cannot pass in a test: the first refusal is injected
		let refused = false;
		await page.route("**/api/v1/settings", async (route) => {
			if (route.request().method() === "PATCH" && !refused) {
				refused = true;
				await route.fulfill({ status: 403, json: { code: "mfa_stepup_required", message: "a recent second factor is needed", request_id: "e2e" } });
				return;
			}
			await route.fallback();
		});
		await page.goto("/admin/security");
		const group = page.getByRole("list", { name: "Step-up groups" }).getByRole("switch").first();
		const before = await group.getAttribute("aria-checked");
		await group.click();
		const prompt = page.getByRole("dialog", { name: "Confirm it is you" });
		await expect(prompt).toBeVisible();
		await prompt.getByRole("button", { name: "Use a recovery code" }).click();
		await prompt.getByLabel("Recovery code").fill(recovery[0] ?? "");
		await prompt.getByRole("button", { name: "Confirm" }).click();
		await expect(group).toHaveAttribute("aria-checked", before === "true" ? "false" : "true");
		expect(refused).toBe(true);

		const plainPage = await pageFor(browser, await SmokeApi.signIn(plain.username, plain.password));
		await plainPage.goto("/admin/security");
		await expect(plainPage.getByRole("heading", { name: "Page not found", level: 1 })).toBeVisible();
	});
});
