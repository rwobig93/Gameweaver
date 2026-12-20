import { expect, test } from "@playwright/test";
import { World } from "./fixtures/world";

test.describe("hosts", () => {
	test("the add-host dialog flips to enrolled and then connected", async ({ page }) => {
		const world = new World(page);
		world.route("POST", /^\/hosts\/enrollments$/, () => ({
			status: 201,
			json: {
				ca_sha256: "ab".repeat(32),
				commands: { linux: "woven enroll --token t", linux_package: "woven enroll --token t", windows: "woven.exe enroll --token t" },
				expires_at: new Date(Date.now() + 30 * 60_000).toISOString(),
				id: "enr-1",
				label: "Bravo",
				server_url: "https://gameweaver.example.test",
				token: "one-time-token-value",
			},
		}));
		world.route("GET", /^\/hosts\/woven-installers$/, () => ({
			json: { files: [], manifest_file: "m", signature_file: "s", status: "unavailable", reason: "not bundled", version: null },
		}));
		await world.install();
		await page.goto("/hosts");
		await page.getByRole("button", { name: "Add host" }).first().click();
		const dialog = page.getByRole("dialog", { name: "Add host" });
		await dialog.getByLabel("Name").fill("Bravo");
		await dialog.getByRole("button", { name: "Create token" }).click();
		await expect(dialog.getByText("Waiting for Woven to connect...")).toBeVisible();

		const arrived = world.makeHost("Bravo", "00000000-0000-4000-8000-0000000000a2");
		arrived.status = "offline";
		world.hosts.push(arrived);
		await expect(dialog.getByText(/Enrolled as Bravo/)).toBeVisible({ timeout: 10_000 });

		arrived.status = "online";
		await expect(dialog.getByText("Connected: Bravo")).toBeVisible({ timeout: 10_000 });
		await expect(dialog.getByRole("button", { name: "Done" })).toBeVisible();
	});
});
