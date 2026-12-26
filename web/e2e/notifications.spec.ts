import { expect, type Page, test } from "@playwright/test";

const SESSION = {
	banners: { top: null, bottom: null },
	csrf: { header: "x-gw-csrf", value: "1" },
	insecure_cookie: false,
	permissions: { admin: false, roles: [], verbs: [] },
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

async function signedIn(page: Page, unread: { count: number }): Promise<void> {
	await page.route("**/api/v1/session", (route) => route.fulfill({ json: SESSION }));
	await page.route("**/api/v1/notifications?**", (route) =>
		route.fulfill({
			json: {
				items:
					unread.count > 0
						? [
								{
									id: "n1",
									level: "error",
									title: "Backup failed",
									body: "Survival",
									link: "/servers/s1",
									created_at: "2029-01-01T00:00:00Z",
									read_at: null,
								},
							]
						: [],
				next_before: null,
				unread: unread.count,
			},
		}),
	);
	await page.route("**/api/v1/notifications/read-all", async (route) => {
		unread.count = 0;
		await route.fulfill({ json: { marked: 1 } });
	});
}

test.describe("notifications", () => {
	test("the bell shows the unread count and the center clears it", async ({ page }) => {
		await signedIn(page, { count: 3 });
		await page.goto("/");
		await expect(page.getByRole("button", { name: "Notifications, 3 unread" })).toBeVisible();
		await expect(page.getByTestId("notification-count")).toHaveText("3");
		await page.getByRole("button", { name: "Notifications, 3 unread" }).click();
		await expect(page.getByRole("heading", { name: "Notifications", level: 1 })).toBeVisible();
		await expect(page.getByText("Backup failed")).toBeVisible();
		await page.getByRole("button", { name: "Mark all read" }).click();
		await expect(page.getByRole("button", { name: "Notifications", exact: true })).toBeVisible();
	});
});
