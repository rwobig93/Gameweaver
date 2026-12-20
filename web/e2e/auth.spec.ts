import { expect, type Page, type Route, test } from "@playwright/test";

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

const SIGNED_IN = { mfa_required: false, mfa_enrollment_required: false, user: SESSION.user };
const PASSWORD = `${crypto.randomUUID()}-pw`;

const respond = (route: Route, body: unknown, status = 200) => route.fulfill({ status, json: body });
const refuse = (route: Route, code: string, message: string, status = 403) => route.fulfill({ status, json: { code, message, request_id: "r1" } });

async function mockProviders(page: Page, providers: unknown[], ssoOnly = false, registrationEnabled = false): Promise<void> {
	await page.route("**/api/v1/auth/providers", (route) => respond(route, { providers, sso_only: ssoOnly, registration_enabled: registrationEnabled }));
	await page.route("**/api/v1/setup", (route) => respond(route, { required: false }));
}

const CORP = { slug: "corp", display_name: "Corp SSO", kind: "oidc" };
const SMTP_SETTINGS = {
	groups: [
		{
			name: "smtp",
			settings: [
				{ key: "smtp.host", value: "", read_only: false },
				{ key: "smtp.port", value: 587, read_only: false },
				{ key: "smtp.tls_mode", value: "starttls", read_only: false },
				{ key: "smtp.username", value: "", read_only: false },
				{ key: "smtp.password", value: null, read_only: false },
				{ key: "smtp.from_address", value: "", read_only: false },
				{ key: "smtp.from_name", value: "Gameweaver", read_only: false },
				{ key: "smtp.ca_certificate", value: "", read_only: false },
				{ key: "smtp.trust_all_certificates", value: false, read_only: false },
			],
		},
	],
};

test.describe("provider sign-in", () => {
	test("a provider login lands on /login/sso and then the original deep link", async ({ page }) => {
		await mockProviders(page, [CORP]);
		let signedIn = false;
		await page.route("**/api/v1/session", (route) => (signedIn ? respond(route, SESSION) : refuse(route, "unauthorized", "Sign in", 401)));
		await page.route("**/api/v1/auth/oidc/corp/start**", (route) => {
			signedIn = true;
			const returnTo = new URL(route.request().url()).searchParams.get("return_to") ?? "/";
			return route.fulfill({ status: 303, headers: { location: `/login/sso?flow=login&result=ok&return_to=${encodeURIComponent(returnTo)}` } });
		});

		await page.goto("/servers?tab=files");
		await expect(page).toHaveURL(/\/login\?return_to=/);
		await page.getByRole("link", { name: "Sign in with Corp SSO" }).click();
		await expect(page).toHaveURL(/\/servers\?tab=files(&|$)/);
		await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toBeVisible();
	});

	test("a forged return path on the landing page goes to the dashboard", async ({ page }) => {
		await page.route("**/api/v1/session", (route) => respond(route, SESSION));
		await page.goto("/login/sso?flow=login&result=ok&return_to=%2F%2Fevil.example");
		await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
		expect(new URL(page.url()).host).toBe("127.0.0.1:5173");
	});

	test("a failed provider sign-in explains why and offers a retry", async ({ page }) => {
		await mockProviders(page, [CORP]);
		await page.route("**/api/v1/session", (route) => refuse(route, "unauthorized", "Sign in", 401));
		await page.goto("/login/sso?flow=login&result=error&reason=not_linked&return_to=%2Fservers");
		await expect(page.getByRole("alert")).toContainText("not linked to a Gameweaver user");
		await page.getByRole("button", { name: "Try again" }).click();
		await expect(page).toHaveURL(/\/login\?return_to=%2Fservers(%3F|$)/);
	});

	test("sso_only hides the local form and ?local=1 restores it", async ({ page }) => {
		await mockProviders(page, [CORP], true);
		await page.route("**/api/v1/session", (route) => refuse(route, "unauthorized", "Sign in", 401));
		await page.goto("/login");
		await expect(page.getByRole("link", { name: "Sign in with Corp SSO" })).toBeVisible();
		await expect(page.getByLabel("Username")).toHaveCount(0);
		await page.goto("/login?local=1");
		await expect(page.getByLabel("Username")).toBeVisible();
		await expect(page.getByLabel("Password", { exact: true })).toBeVisible();
	});

	test("the create-an-account link and the register form follow registration_enabled", async ({ page }) => {
		await page.route("**/api/v1/session", (route) => refuse(route, "unauthorized", "Sign in", 401));
		await mockProviders(page, [], false, true);
		await page.goto("/login");
		await page.getByRole("link", { name: "Create an account" }).click();
		await expect(page).toHaveURL(/\/register$/);
		await expect(page.getByLabel("Username")).toBeVisible();
	});

	test("without registration there is no link and /register says it is closed", async ({ page }) => {
		await page.route("**/api/v1/session", (route) => refuse(route, "unauthorized", "Sign in", 401));
		await mockProviders(page, [], false, false);
		await page.goto("/login");
		await expect(page.getByLabel("Username")).toBeVisible();
		await expect(page.getByRole("link", { name: "Create an account" })).toHaveCount(0);
		await page.goto("/register");
		await expect(page.getByRole("alert")).toContainText("Registration is not open");
		await expect(page.getByLabel("Username")).toHaveCount(0);
	});
});

test.describe("second factor", () => {
	test("the challenge blocks the dashboard until the code is entered", async ({ page }) => {
		await mockProviders(page, []);
		let verified = false;
		await page.route("**/api/v1/session", (route) => (verified ? respond(route, SESSION) : refuse(route, "mfa_required", "Enter the code")));
		await page.route("**/api/v1/auth/mfa", (route) => {
			verified = true;
			return respond(route, SIGNED_IN);
		});
		await page.goto("/servers");
		await expect(page).toHaveURL(/\/mfa\?return_to=%2Fservers(%3F|$)/);
		await expect(page.getByRole("heading", { name: "Two-factor authentication", level: 1 })).toBeVisible();
		await page.getByLabel("Authenticator code").fill("123456");
		await page.getByRole("button", { name: "Verify" }).click();
		await expect(page).toHaveURL(/\/servers(\?|$)/);
		await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toBeVisible();
	});

	test("a role that requires MFA reaches the dashboard only after a confirmed code", async ({ page }) => {
		let enrolled = false;
		const session = () => ({ ...SESSION, session: { ...SESSION.session, mfa_enrollment_required: !enrolled } });
		await page.route("**/api/v1/session", (route) => respond(route, session()));
		await page.route("**/api/v1/me/mfa", (route) => respond(route, { enabled: enrolled, enabled_at: null, pending: false, recovery_codes_left: 0 }));
		let beginBody: unknown = null;
		await page.route("**/api/v1/me/mfa/totp/begin", (route) => {
			beginBody = route.request().postDataJSON();
			return respond(route, {
				secret: "ABCDEFGHIJKLMNOP",
				otpauth_uri: "otpauth://totp/Gameweaver:ada?secret=ABCDEFGHIJKLMNOP",
				qr_svg: '<svg xmlns="http://www.w3.org/2000/svg" width="200" height="200"><rect width="200" height="200" fill="#fff"/></svg>',
			});
		});
		await page.route("**/api/v1/me/mfa/totp/confirm", (route) => {
			enrolled = true;
			return respond(route, { recovery_codes: ["aaaaaaaaaa", "bbbbbbbbbb"] });
		});

		await page.goto("/");
		await expect(page).toHaveURL(/\/account\/mfa\?return_to=%2F$/);
		await expect(page.getByRole("heading", { name: "Set up two-factor authentication", level: 1 })).toBeVisible();

		await page.getByLabel("Current password").fill(PASSWORD);
		await page.getByRole("button", { name: "Continue" }).click();
		expect(beginBody).toEqual({ password: PASSWORD });
		await expect(page.getByRole("img", { name: "QR code for your authenticator app" })).toBeVisible();
		await expect(page.locator("[style]")).toHaveCount(0);
		await page.getByLabel("Code from the app").fill("123456");
		await page.getByRole("button", { name: "Turn on two-factor authentication" }).click();

		await expect(page.getByRole("list", { name: "Recovery codes" })).toBeVisible();
		await page.getByRole("switch", { name: "I have saved these codes" }).click();
		await page.getByRole("button", { name: "Continue" }).click();
		await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
	});

	test("the first-run admin lands on the dashboard without an enrollment prompt", async ({ page }) => {
		await page.route("**/api/v1/session", (route) => respond(route, SESSION));
		await page.goto("/");
		await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
		await expect(page).toHaveURL(/\/$/);
	});
});

test.describe("first-run email step", () => {
	async function reachEmailStep(page: Page): Promise<void> {
		let signedIn = false;
		await page.route("**/api/v1/setup", (route) => {
			if (route.request().method() === "POST") {
				signedIn = true;
				return respond(route, SIGNED_IN, 201);
			}
			return respond(route, { required: !signedIn });
		});
		await page.route("**/api/v1/session", (route) => (signedIn ? respond(route, SESSION) : refuse(route, "unauthorized", "Sign in", 401)));
		await page.route("**/api/v1/settings", (route) => respond(route, SMTP_SETTINGS));
		await page.goto("/setup");
		await page.getByLabel("Setup token").fill("token-value");
		await page.getByLabel("Admin username").fill("ada");
		await page.getByLabel("Email").fill("ada@example.test");
		await page.getByLabel("Password", { exact: true }).fill(PASSWORD);
		await page.getByRole("button", { name: "Create admin account" }).click();
		await expect(page.getByLabel("SMTP server")).toBeVisible();
		await expect(page.getByLabel("Send test email to")).toHaveValue("ada@example.test");
	}

	test("Validate shows an authentication failure and Finish unlocks after a test send", async ({ page }) => {
		await page.route("**/api/v1/admin/smtp/validate", (route) =>
			respond(route, {
				ok: false,
				certificate_verification_off: false,
				status: "configured",
				stages: [
					{ stage: "config", outcome: "ok", message: "settings are valid" },
					{ stage: "dns", outcome: "ok", message: "name resolved" },
					{ stage: "connect", outcome: "ok", message: "connected" },
					{ stage: "tls", outcome: "ok", message: "encrypted" },
					{ stage: "auth", outcome: "failed", message: "the server refused the user name or password" },
				],
			}),
		);
		await page.route("**/api/v1/admin/smtp/test", (route) =>
			respond(route, { ok: true, message: "ok", server_response: "250 queued", status: "verified" }),
		);
		await reachEmailStep(page);

		await page.getByLabel("SMTP server").fill("smtp.example.test");
		await page.getByLabel("From address").fill("gameweaver@example.test");
		await page.getByRole("button", { name: "Validate" }).click();
		await expect(page.getByRole("list", { name: "Connection check" })).toContainText("Sign-in: failed. the server refused the user name or password");
		await expect(page.getByRole("button", { name: "Finish" })).toBeDisabled();

		await page.getByRole("button", { name: "Send test email" }).click();
		await expect(page.getByRole("status").filter({ hasText: "accepted" })).toBeVisible();
		await expect(page.getByRole("button", { name: "Finish" })).toBeEnabled();
		await page.getByRole("button", { name: "Finish" }).click();
		await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
	});

	test("a step-up demand opens the code prompt and the save completes after a valid code", async ({ page }) => {
		await page.route("**/api/v1/auth/mfa", (route) => respond(route, SIGNED_IN));
		await page.route("**/api/v1/admin/smtp/test", (route) => respond(route, { ok: true, message: "ok", server_response: null, status: "verified" }));

		await reachEmailStep(page);
		let saves = 0;
		await page.route("**/api/v1/settings", (route) => {
			if (route.request().method() === "PATCH") {
				saves += 1;
				return saves === 1 ? refuse(route, "mfa_stepup_required", "Confirm with a fresh code") : respond(route, SMTP_SETTINGS);
			}
			return respond(route, SMTP_SETTINGS);
		});
		await page.getByLabel("SMTP server").fill("smtp.example.test");
		await page.getByLabel("From address").fill("gameweaver@example.test");
		await page.getByRole("button", { name: "Send test email" }).click();
		const dialog = page.getByRole("dialog", { name: "Confirm it is you" });
		await expect(dialog).toBeVisible();
		await dialog.getByLabel("Authenticator code").fill("123456");
		await dialog.getByRole("button", { name: "Confirm" }).click();
		await expect(page.getByRole("status").filter({ hasText: "accepted" })).toBeVisible();
		expect(saves).toBe(2);
	});

	test("the re-auth modal keeps a form draft across an expired session", async ({ page }) => {
		let expired = true;
		await page.route("**/api/v1/admin/smtp/validate", (route) => {
			if (expired) {
				return refuse(route, "unauthorized", "Sign in", 401);
			}
			return respond(route, {
				ok: true,
				certificate_verification_off: false,
				status: "validated",
				stages: [{ stage: "config", outcome: "ok", message: "settings are valid" }],
			});
		});
		await page.route("**/api/v1/auth/login", (route) => {
			expired = false;
			return respond(route, SIGNED_IN);
		});
		await reachEmailStep(page);

		await page.getByLabel("SMTP server").fill("smtp.draft.example.test");
		await page.getByRole("button", { name: "Validate" }).click();
		const dialog = page.getByRole("dialog", { name: "Your session expired" });
		await expect(dialog).toBeVisible();
		await dialog.getByLabel("Password", { exact: true }).fill(PASSWORD);
		await dialog.getByRole("button", { name: "Sign in" }).click();
		await expect(dialog).toBeHidden();
		await expect(page.getByRole("list", { name: "Connection check" })).toContainText("settings are valid");
		await expect(page.getByLabel("SMTP server")).toHaveValue("smtp.draft.example.test");
	});
});

test.describe("email account pages", () => {
	test("forgot password shows the same message for a known and an unknown address", async ({ page }) => {
		await page.route("**/api/v1/session", (route) => refuse(route, "unauthorized", "Sign in", 401));
		await page.route("**/api/v1/auth/forgot", (route) => respond(route, { message: "if the request can be fulfilled, an email is on its way" }, 202));
		const messages: string[] = [];
		for (const address of ["known@example.test", "unknown@example.test"]) {
			await page.goto("/forgot-password");
			await page.getByLabel("Email").fill(address);
			await page.getByRole("button", { name: "Send reset link" }).click();
			messages.push((await page.getByRole("status").innerText()).trim());
		}
		expect(messages[0]).toBe(messages[1]);
		expect(messages[0]).toContain("If that address belongs to an account");
	});

	test("a reset link from the mailbox sets a new password without sending the fragment to the server", async ({ page }) => {
		let body: unknown = null;
		let requestedUrl = "";
		await page.route("**/api/v1/auth/reset", (route) => {
			body = route.request().postDataJSON();
			requestedUrl = route.request().url();
			return route.fulfill({ status: 204 });
		});
		await page.goto("/reset-password#token=abc123def");
		await page.getByLabel("New password").fill(PASSWORD);
		await page.getByRole("button", { name: "Set new password" }).click();
		await expect(page.getByRole("status")).toContainText("Your password was changed");
		expect(body).toEqual({ token: "abc123def", password: PASSWORD });
		expect(requestedUrl).not.toContain("abc123def");
		expect(page.url()).not.toContain("abc123def");
	});

	test("an expired confirmation link says so", async ({ page }) => {
		await page.route("**/api/v1/auth/verify-email", (route) => refuse(route, "validation", "the link is invalid or has expired", 400));
		await page.goto("/verify-email#token=old");
		await expect(page.getByRole("alert")).toContainText("the link is invalid or has expired");
	});

	test("an invitation creates the account", async ({ page }) => {
		let body: unknown = null;
		await page.route("**/api/v1/invitations/accept", (route) => {
			body = route.request().postDataJSON();
			return respond(route, { user: SESSION.user }, 201);
		});
		await page.goto("/accept-invitation#token=inv-token");
		await page.getByLabel("Username").fill("grace");
		await page.getByLabel("Password", { exact: true }).fill(PASSWORD);
		await page.getByRole("button", { name: "Create account" }).click();
		await expect(page.getByRole("status")).toContainText("Your account is ready");
		expect(body).toEqual({ token: "inv-token", username: "grace", password: PASSWORD });
	});
});
