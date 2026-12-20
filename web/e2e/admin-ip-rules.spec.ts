import { expect, type Route, test } from "@playwright/test";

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

const LISTING = { rules: [], enabled: true, allowlist_mode: false, your_ip: "192.0.2.10", your_ip_local: false };
const LOCKOUT = {
	code: "ip_rule_locks_out_caller",
	message: "this change would block your own address 192.0.2.10 because no allow rule would cover it",
	request_id: "r2",
};

const respond = (route: Route, body: unknown, status = 200) => route.fulfill({ status, json: body });

test.describe("IP rules", () => {
	test("adding an allowlist that excludes the admin's own address warns before it applies", async ({ page }) => {
		await page.route("**/api/v1/session", (route) => respond(route, SESSION));
		const sent: unknown[] = [];
		await page.route("**/api/v1/ip-rules", (route) => {
			if (route.request().method() === "POST") {
				sent.push(route.request().postDataJSON());
				return respond(route, LOCKOUT, 409);
			}
			return respond(route, LISTING);
		});

		await page.goto("/admin/ip-rules");
		await expect(page.getByRole("heading", { name: "IP rules", level: 1 })).toBeVisible();
		await page.getByRole("button", { name: "Add rule" }).click();
		const dialog = page.getByRole("dialog", { name: "Add IP rule" });
		await dialog.getByLabel("Address or range").fill("198.51.100.0/24");
		await dialog.getByRole("combobox", { name: "Action" }).click();
		await page.getByRole("option", { name: "Allow" }).click();
		await expect(dialog.getByText("This turns on allowlist mode")).toBeVisible();
		await dialog.getByRole("button", { name: "Add rule" }).click();

		const warning = dialog.getByRole("alert");
		await expect(warning).toContainText("This change would lock you out");
		await expect(warning).toContainText("192.0.2.10");
		await expect(dialog.getByRole("button", { name: "Add anyway and lose access" })).toBeVisible();
		expect(sent).toEqual([expect.objectContaining({ cidr: "198.51.100.0/24", action: "allow", confirm_lockout: false })]);
	});
});
