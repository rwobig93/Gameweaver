import { expect, test } from "@playwright/test";
import { IDS, World } from "./fixtures/world";

const NEW_ID = "00000000-0000-4000-8000-0000000000b9";

const OPTIONS = {
	hosts: [
		{ id: IDS.host, name: "Alpha", os: "linux", status: "online", eligible: true, reason: null, cost: 0, affordable: true },
		{
			id: "00000000-0000-4000-8000-0000000000a9",
			name: "Beta",
			os: "linux",
			status: "offline",
			eligible: false,
			reason: "offline",
			cost: 0,
			affordable: true,
		},
	],
	ports: { state: "ports", ports: [{ role: "game", port: 25565, transports: ["tcp"] }] },
	acceptances: [{ kind: "eula", required: true, url: "https://example.test/eula" }],
	passwords: [],
	name: null,
	variables: [],
	currency: null,
	settings: [{ name: "max_players", label: "Max players", unit: null, min: 1, max: 100, default: 20, game_default: null, required: true, advanced: false }],
};

test.describe("create-server wizard", () => {
	test("walks every step, creates the server once and lands on its activity", async ({ page }) => {
		const world = new World(page);
		world.servers = [];
		const password = crypto.randomUUID();
		let created = 0;
		let key: string | undefined;
		world.route("GET", /^\/servers\/create-options$/, () => ({ json: OPTIONS }));
		world.route("POST", /^\/servers$/, (request) => {
			created += 1;
			const body = request.body as { name: string };
			const server = world.makeServer(body.name, "installing", NEW_ID);
			world.servers.push(server);
			return { status: 202, json: { activity_id: "a-1", server } };
		});
		page.on("request", (request) => {
			if (request.method() === "POST" && new URL(request.url()).pathname === "/api/v1/servers") {
				key = request.headers()["idempotency-key"];
			}
		});
		await world.install();
		await page.goto("/servers/new");

		await page.getByRole("radio", { name: /Minecraft/ }).click();
		await page.getByRole("button", { name: "Next" }).click();
		const beta = page.getByRole("radio", { name: /Beta/ });
		await expect(beta).toBeDisabled();
		await page.getByRole("radio", { name: /Alpha/ }).click();
		await page.getByRole("button", { name: "Next" }).click();
		await page.getByLabel(/Max players/).fill("16");
		await page.getByRole("button", { name: "Next" }).click();
		await page.getByRole("textbox", { name: "Server name" }).fill("Survival");
		await page.getByRole("textbox", { name: "Join password" }).fill(password);
		await page.getByRole("button", { name: "Next" }).click();

		await page.getByRole("button", { name: "Create and start" }).click();
		await expect(page.getByRole("alert")).toContainText("Accept the end user license agreement");
		expect(created).toBe(0);
		await page.getByLabel(/I accept the end user license agreement/).check();
		await page.getByRole("button", { name: "Create and start" }).dblclick();

		await expect(page).toHaveURL(new RegExp(`/servers/${NEW_ID}\\?tab=activity`));
		expect(created).toBe(1);
		expect(key).toMatch(/^[0-9a-f-]{36}$/);
		const body = world.requests.find((request) => request.method === "POST" && request.path === "/servers")?.body;
		expect(body).toMatchObject({ name: "Survival", host_id: IDS.host, game_id: IDS.game, eula_accepted: true, max_players: 16 });
		expect(world.requests.some((request) => request.path === `/servers/${NEW_ID}/start`)).toBe(true);
		expect(await page.evaluate(() => JSON.stringify({ ...sessionStorage }))).not.toContain(password);
	});
});
