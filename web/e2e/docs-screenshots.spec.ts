import { mkdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { type BrowserContext, expect, type Locator, type Page, test } from "@playwright/test";
import { SmokeApi, SmtpStub, verifySmtp } from "./fixtures/smoke";

/**
 * Takes the documentation screenshots against a server that `scripts/screenshots.sh` seeded with `gw-server demo seed`.
 * Every page is captured in the Dark theme at 1440x900 unless a test says otherwise; the images land in docs/images/screenshots.
 */

const HERE = dirname(fileURLToPath(import.meta.url));
const OUT = join(HERE, "..", "..", "docs", "images", "screenshots");
const CREDENTIALS_FILE = process.env.GW_DEMO_CREDENTIALS;
const DESKTOP = { width: 1440, height: 900 };
const MOBILE = { width: 390, height: 844 };

interface Account {
	username: string;
	password: string;
}

interface Seeded {
	serverId: string;
	hostId: string;
	gameId: string;
	profileId: string;
	userId: string;
	wizardGameId: string;
	wizardHostId: string;
}

function credentials(): { admin: Account; viewer: Account } {
	if (!CREDENTIALS_FILE) {
		throw new Error("GW_DEMO_CREDENTIALS must name the credentials file written by `gw-server demo seed`; run `bash scripts/screenshots.sh`");
	}
	return JSON.parse(readFileSync(CREDENTIALS_FILE, "utf8")) as { admin: Account; viewer: Account };
}

/** Dynamic regions: dates, relative times, live host figures and charts differ from run to run. */
function dynamicRegions(page: Page): Locator[] {
	return [
		page.locator("time"),
		page.locator('svg[role="img"]'),
		page.locator("[data-live]"),
		page.getByText(/\d{1,2}\/\d{1,2}\/\d{4}/),
		page.getByText(/\b\d+ (seconds?|minutes?|hours?|days?) ago\b|\bjust now\b/i),
		page.getByText(/\bCPU \d+%/),
		page.getByRole("progressbar"),
		page.getByRole("meter"),
		page.getByText(/current .+, average .+, maximum/),
	];
}

async function settle(page: Page): Promise<void> {
	await page.waitForLoadState("networkidle", { timeout: 15_000 }).catch(() => undefined);
	await page
		.locator("h1")
		.first()
		.waitFor({ timeout: 10_000 })
		.catch(() => undefined);
	// Fonts and the first layout pass finish after the network goes quiet
	await page.evaluate(() => document.fonts.ready);
}

/**
 * Takes one screenshot. With `behindDialog`, the page under the open dialog is hidden instead of masked, so a mask never
 * covers the dialog and the live figures behind it cannot change the image.
 */
async function shoot(page: Page, name: string, options: { behindDialog?: boolean } = {}): Promise<void> {
	await settle(page);
	await page.screenshot({
		path: join(OUT, `${name}.png`),
		animations: "disabled",
		caret: "hide",
		...(options.behindDialog ? { style: "main { visibility: hidden !important; }" } : { mask: dynamicRegions(page), maskColor: "#6b7280" }),
	});
}

/** Saves the theme on the account and in this browser so signed-in and public layouts agree. */
async function chooseTheme(page: Page, theme: string): Promise<void> {
	const session = (await (await page.request.get("/api/v1/session")).json()) as { csrf: { header: string; value: string } };
	const saved = await page.request.patch("/api/v1/me/preferences", { data: { theme }, headers: { [session.csrf.header]: session.csrf.value } });
	expect(saved.ok()).toBe(true);
	await page.goto("/account/themes");
	await page.evaluate((id) => window.localStorage.setItem("gw.theme", id), theme);
}

async function firstId(page: Page, url: string, pick?: (item: Record<string, unknown>) => boolean): Promise<string> {
	const body = (await (await page.request.get(url)).json()) as { items: Record<string, unknown>[] };
	const item = pick ? body.items.find(pick) : body.items[0];
	const id = item?.id;
	if (typeof id !== "string") {
		throw new Error(`no matching item at ${url}`);
	}
	return id;
}

test.describe.configure({ mode: "serial" });

test.describe("documentation screenshots", () => {
	let admin: SmokeApi;
	let stub: SmtpStub;
	let state: Awaited<ReturnType<BrowserContext["storageState"]>>;
	let context: BrowserContext;
	let page: Page;
	let seeded: Seeded;

	test.beforeAll(async ({ browser }) => {
		mkdirSync(OUT, { recursive: true });
		const { admin: account } = credentials();
		admin = await SmokeApi.signIn(account.username, account.password);
		stub = new SmtpStub();
		await verifySmtp(admin, await stub.start());
		context = await admin.browserContext(browser);
		state = await context.storageState();
		await context.close();
		context = await browser.newContext({ storageState: state, viewport: DESKTOP, reducedMotion: "reduce", colorScheme: "dark" });
		page = await context.newPage();
		await page.goto("/");
		await chooseTheme(page, "dark");
		const session = (await (await page.request.get("/api/v1/session")).json()) as { user: { id: string } };
		const gameId = await firstId(page, "/api/v1/games?q=Minecraft", (item) => item.slug === "minecraft-java");
		seeded = {
			userId: session.user.id,
			serverId: await firstId(page, "/api/v1/servers", (item) => item.name === "Survival World"),
			hostId: await firstId(page, "/api/v1/hosts", (item) => item.name === "Rack 1"),
			gameId,
			profileId: await firstId(page, "/api/v1/profiles", (item) => item.game_id === gameId && item.kind === "default"),
			wizardGameId: gameId,
			wizardHostId: await firstId(page, "/api/v1/hosts", (item) => item.name === "Rack 2"),
		};
	});

	test.afterAll(async () => {
		await context?.close();
		await stub?.stop();
		await admin?.dispose();
	});

	test("login and account recovery", async ({ browser }) => {
		for (const [path, name] of [
			["/login", "login"],
			["/forgot-password", "forgot-password"],
		] as const) {
			const fresh = await browser.newContext({ viewport: DESKTOP, reducedMotion: "reduce", colorScheme: "dark" });
			await fresh.addInitScript(() => window.localStorage.setItem("gw.theme", "dark"));
			const view = await fresh.newPage();
			await view.goto(path);
			await shoot(view, name);
			await fresh.close();
		}
	});

	test("dashboard", async () => {
		await page.goto("/");
		await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
		await shoot(page, "dashboard");
	});

	test("servers list", async () => {
		await page.goto("/servers");
		await expect(page.getByText("Survival World").first()).toBeVisible();
		await shoot(page, "servers-list");
	});

	for (const tab of ["overview", "console", "config", "backups", "metrics"]) {
		test(`server detail: ${tab}`, async () => {
			await page.goto(`/servers/${seeded.serverId}?tab=${tab}`);
			await expect(page.getByRole("tab", { selected: true })).toBeVisible();
			// The first metrics report from the demo host fills in the player count
			await expect(page.getByText("4 of 20").first()).toBeVisible();
			if (tab === "console") {
				await expect(page.getByText("Server started and listening").first()).toBeVisible();
			}
			await shoot(page, `server-${tab}`);
		});
	}

	test("create server wizard: first and last step", async () => {
		await page.goto("/servers/new");
		await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
		await shoot(page, "wizard-game");
		const draft = {
			step: "review",
			values: {
				gameId: seeded.wizardGameId,
				hostId: seeded.wizardHostId,
				sharedProfileId: "",
				name: "Weekend Build",
				isPrivate: false,
				eulaAccepted: true,
				maxPlayers: "12",
				memoryMinMb: "1024",
				memoryMaxMb: "4096",
				portMode: "auto",
				ports: { game: "", peer: "", query: "", rcon: "" },
			},
		};
		await page.evaluate(
			([key, value]) => window.sessionStorage.setItem(key as string, value as string),
			[`gw.create-server.draft.${seeded.userId}`, JSON.stringify(draft)],
		);
		await page.goto("/servers/new");
		await expect(page.getByText("Weekend Build").first()).toBeVisible();
		await shoot(page, "wizard-review");
		await page.evaluate((key) => window.sessionStorage.removeItem(key), `gw.create-server.draft.${seeded.userId}`);
	});

	test("hosts list, host detail and the add host dialog", async () => {
		await page.goto("/hosts");
		await expect(page.getByText("Rack 1").first()).toBeVisible();
		await shoot(page, "hosts-list");
		await page.goto(`/hosts/${seeded.hostId}`);
		await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
		await shoot(page, "host-detail");
		await page.goto("/hosts");
		await page.getByRole("button", { name: "Add host" }).first().click();
		await expect(page.getByRole("dialog")).toBeVisible();
		await shoot(page, "host-add", { behindDialog: true });
	});

	test("games grid, game detail and version files", async () => {
		await page.goto("/games");
		await expect(page.getByText("Stonehaven").first()).toBeVisible();
		await shoot(page, "games-grid");
		await page.goto(`/games/${seeded.gameId}`);
		await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
		await shoot(page, "game-detail");
		await page.getByRole("button", { name: "Manage version files" }).click();
		await expect(page.getByRole("dialog")).toBeVisible();
		await shoot(page, "game-version-files", { behindDialog: true });
	});

	test("profile editor", async () => {
		await page.goto(`/profiles/${seeded.profileId}`);
		await expect(page.getByRole("tab", { name: "Config" })).toBeVisible();
		await shoot(page, "profile-editor");
	});

	test("account themes and admin settings", async () => {
		await page.goto("/account/themes");
		await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
		await shoot(page, "account-themes");
		await page.goto("/admin/settings");
		await expect(page.getByRole("heading", { name: "General", level: 2 })).toBeVisible();
		await shoot(page, "admin-settings");
	});

	test("mobile dashboard", async ({ browser }) => {
		const narrow = await browser.newContext({
			storageState: state,
			viewport: MOBILE,
			reducedMotion: "reduce",
			colorScheme: "dark",
			isMobile: true,
			hasTouch: true,
		});
		await narrow.addInitScript(() => window.localStorage.setItem("gw.theme", "dark"));
		const view = await narrow.newPage();
		await view.goto("/");
		await expect(view.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
		await shoot(view, "dashboard-mobile");
		await narrow.close();
	});

	test("bright theme dashboard", async () => {
		await chooseTheme(page, "bright");
		await page.goto("/");
		await expect(page.locator("html")).toHaveAttribute("data-theme", "bright");
		await shoot(page, "dashboard-bright");
		await chooseTheme(page, "dark");
	});
});
