import AxeBuilder from "@axe-core/playwright";
import { expect, type Page, test } from "@playwright/test";
import { IDS, type Request, World } from "./fixtures/world";

const PROFILE_ID = "00000000-0000-4000-8000-0000000000d1";
const NOW = "2026-12-01T10:00:00Z";

function report(dryRun: boolean) {
	return {
		dry_run: dryRun,
		kind: "profile",
		origin: null,
		review_required: false,
		issues: [],
		diff: [{ change: "changed", section: "items", key: "server.properties: [] motd" }],
		report: { dry_run: dryRun, new: [], updated: [], unchanged: [], rejected: [] },
		shared_profile: { game_slug: "minecraft", id: dryRun ? null : "p1", name: "Creative" },
	};
}

function profile(steps: string[]) {
	return {
		allow_auto_delete: false,
		created_at: NOW,
		definition: {
			schema_version: 1,
			resources: [],
			launch: steps.map((key, priority) => ({ key, os: null, executable: `bin/${key}`, interpreter: null, args: [], priority })),
		},
		game_id: IDS.game,
		id: PROFILE_ID,
		kind: "default",
		name: "Default",
		origin: "manual",
		owner_id: null,
		review_required: false,
		schema_version: 1,
		updated_at: NOW,
		version: 1,
	};
}

async function importDocument(page: Page, world: World, label: string): Promise<Request[]> {
	await page.getByRole("button", { name: label, exact: true }).first().click();
	await expect(page.getByRole("button", { name: "Apply import" })).toBeDisabled();
	await page.getByLabel("Document file").setInputFiles({ name: "profile.json", mimeType: "application/json", buffer: Buffer.from('{"kind":"profile"}') });
	const preview = page.getByRole("region", { name: "Import report" });
	await expect(preview).toContainText("Preview, nothing written");
	await expect(preview).toContainText("server.properties: [] motd");
	await page.getByRole("button", { name: "Apply import" }).click();
	await expect(page.getByText("Imported", { exact: true })).toBeVisible();
	return world.requests.filter((request) => request.path === "/portable/import");
}

test.describe("games and profiles", () => {
	test("importing a game document previews with a dry run and writes only after Apply", async ({ page }) => {
		const world = new World(page);
		world.route("POST", /^\/portable\/import$/, (request) => ({ json: report(request.query.get("dry_run") === "true") }));
		await world.install();
		await page.goto("/games");
		const calls = await importDocument(page, world, "Import");
		expect(calls.map((call) => call.query.get("dry_run"))).toEqual(["true", "false"]);
	});

	test("importing a profile document previews with a dry run and writes only after Apply", async ({ page }) => {
		const world = new World(page);
		world.route("POST", /^\/portable\/import$/, (request) => ({ json: report(request.query.get("dry_run") === "true") }));
		await world.install();
		await page.goto("/profiles");
		const calls = await importDocument(page, world, "Import");
		expect(calls.map((call) => call.query.get("dry_run"))).toEqual(["true", "false"]);
	});

	test("the version check tester shows what each selector extracted without saving", async ({ page }) => {
		const world = new World(page);
		world.route("GET", /^\/games\/[^/]+\/version-check$/, () => ({ status: 404, json: world.error("not_found", "no version check") }));
		world.route("GET", /^\/games\/[^/]+\/versions$/, () => ({ json: [] }));
		world.route("GET", /^\/games\/[^/]+\/files$/, () => ({ json: [] }));
		world.route("POST", /^\/games\/[^/]+\/version-check\/test$/, () => ({
			json: {
				version: "2.4.1",
				download_url: "https://downloads.example.test/server-2.4.1.zip",
				file_name: null,
				hash: null,
				follow_url: null,
				systems: [],
				errors: [],
			},
		}));
		await world.install();
		await page.goto(`/games/${IDS.game}`);
		const section = page.getByRole("region", { name: "Version check" });
		await expect(section.getByRole("button", { name: "Test the check" })).toBeDisabled();
		await section.getByLabel("URL to fetch").fill("https://updates.example.test/latest.json");
		await section.getByLabel("Version selector").fill("$.latest.release");
		await section.getByRole("button", { name: "Test the check" }).click();
		const result = page.getByRole("region", { name: "Check result" });
		await expect(result).toContainText("2.4.1");
		await expect(result).toContainText("https://downloads.example.test/server-2.4.1.zip");
		const sent = world.requests.find((request) => request.path.endsWith("/version-check/test"));
		expect(sent?.body).toMatchObject({ config: { url: "https://updates.example.test/latest.json", version_selector: "$.latest.release" } });
		expect(world.requests.some((request) => request.method === "PUT" && request.path.endsWith("/version-check"))).toBe(false);
	});

	test("launch steps reorder with the buttons and the keyboard and save in the new order", async ({ page }) => {
		const world = new World(page);
		const stored = profile(["alpha", "bravo", "charlie"]);
		world.route("GET", /^\/profiles\/[^/]+$/, () => ({ json: stored }));
		world.route("GET", /^\/games\/[^/]+\/discovery$/, () => ({
			json: { default_profile_id: PROFILE_ID, default_profile_version: 1, game_id: IDS.game, launch_missing_for: [], reports: [] },
		}));
		world.route("PATCH", /^\/profiles\/[^/]+$/, (request) => {
			const body = request.body as { definition: typeof stored.definition };
			stored.definition = body.definition;
			stored.version += 1;
			return { json: stored };
		});
		await world.install();
		await page.goto(`/profiles/${PROFILE_ID}?tab=startup`);
		const list = page.getByRole("list", { name: "Launch steps in start order" });
		await expect(list.getByRole("listitem")).toHaveCount(3);
		const order = async () => (await list.getByRole("listitem").allInnerTexts()).map((text) => text.match(/(alpha|bravo|charlie)/)?.[1]);

		await page.getByRole("button", { name: "Move charlie up" }).click();
		await expect.poll(order).toEqual(["alpha", "charlie", "bravo"]);

		await page.getByRole("button", { name: /^Reorder alpha/ }).focus();
		await page.keyboard.press("ArrowDown");
		await expect.poll(order).toEqual(["charlie", "alpha", "bravo"]);

		await page.getByRole("button", { name: "Save" }).first().click();
		await expect.poll(() => stored.definition.launch.map((step) => step.key)).toEqual(["charlie", "alpha", "bravo"]);
		expect(world.unhandled).toEqual([]);
	});
});

test.describe("game art", () => {
	const header = (page: Page) => page.locator("main img").first();

	test("a game shows its own picture, and the default one without a picture or when it cannot load", async ({ page }) => {
		const world = new World(page);
		const [game] = world.games;
		if (!game) {
			throw new Error("the world has no game");
		}
		await world.install();

		await page.goto(`/games/${IDS.game}`);
		await expect(header(page)).toHaveAttribute("src", "/images/game-default-horizontal.jpg");

		world.giveArt(game);
		await page.reload();
		await expect(header(page)).toHaveAttribute("src", /\/api\/v1\/games\/[^/]+\/images\/header/);

		world.route("GET", /^\/games\/[^/]+\/images\/header$/, () => ({ status: 404, json: world.error("not_found", "no image") }));
		await page.reload();
		await expect(header(page)).toHaveAttribute("src", "/images/game-default-horizontal.jpg");
	});

	test("a chosen cover file is previewed, uploaded on save and asked about before it is discarded", async ({ page }) => {
		const world = new World(page);
		world.route("GET", /^\/games\/[^/]+\/versions$/, () => ({ json: [] }));
		world.route("PUT", /^\/games\/[^/]+\/images\/cover$/, () => ({ json: world.games[0] }));
		await world.install();
		await page.goto(`/games/${IDS.game}`);
		// A whole 1x1 PNG: a picture the browser cannot decode is replaced by the default one
		const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
		const file = { name: "cover.png", mimeType: "image/png", buffer: Buffer.from(png, "base64") };
		const dialog = page.getByRole("dialog", { name: "Edit game" });
		const uploads = () => world.requests.filter((request) => request.method === "PUT" && request.path.endsWith("/images/cover"));

		await page.getByRole("button", { name: "Edit game" }).click();
		await dialog.getByLabel("Cover image file").setInputFiles(file);
		await expect(dialog.getByRole("group", { name: "Cover image" }).getByRole("img")).toHaveAttribute("src", /^data:image\/png/);
		await page.keyboard.press("Escape");
		const confirm = page.getByRole("alertdialog", { name: "Discard unsaved changes?" });
		await confirm.getByRole("button", { name: "Keep editing" }).click();
		expect(uploads()).toHaveLength(0);

		await dialog.getByRole("button", { name: "Save", exact: true }).click();
		await expect(dialog).toBeHidden();
		expect(uploads()).toHaveLength(1);
	});

	test("adding a game from the catalog opens it, and axe accepts the dialog", async ({ page }) => {
		const world = new World(page);
		const added = world.makeGame("Valheim", "00000000-0000-4000-8000-0000000000c2");
		world.route("GET", /^\/catalog\/builtins$/, () => ({
			json: [
				{
					added: false,
					description: "",
					eula_url: "https://example.test/eula",
					game_id: null,
					id: "valheim",
					java_min_major: null,
					linked: false,
					min_woven_version: "1.0.0",
					name: "Valheim",
					slug: "valheim",
					source_kind: "steam",
					steam_server_app_id: 896660,
					supports_linux: true,
					supports_windows: true,
					tested: false,
				},
			],
		}));
		world.route("POST", /^\/catalog\/builtins\/valheim$/, () => {
			world.games.push({ ...added, managed_by: "catalog", catalog_entry_id: "valheim" });
			return { status: 201, json: added };
		});
		world.route("GET", /^\/games\/[^/]+\/(versions|files)$/, () => ({ json: [] }));
		await world.install();
		await page.goto("/games");
		await page.getByRole("button", { name: "Add from catalog" }).click();
		const dialog = page.getByRole("dialog", { name: "Add a game from the catalog" });
		await expect(dialog.getByRole("list", { name: "Games of the catalog" })).toContainText("Untested");
		expect((await new AxeBuilder({ page }).include("[role=dialog]").analyze()).violations).toEqual([]);
		await dialog.getByRole("button", { name: "Add Valheim" }).click();
		await expect(page.getByRole("heading", { level: 1, name: "Valheim" })).toBeVisible();
		await expect(page.getByText("This game follows the game catalog.")).toBeVisible();
	});
});
