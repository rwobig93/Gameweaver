import { expect, type Page, test } from "@playwright/test";
import { applyTheme, type ThemeChoice, themeFile } from "./fixtures/appearance";
import { SHOWCASE_IDS, Showcase } from "./fixtures/showcase";
import { World } from "./fixtures/world";

const NOW = new Date("2026-12-01T12:00:00Z");
// The animated dot field behind the content; it is decoration and would make every picture several times larger
const HIDDEN_BACKGROUND = ".background-perlin-noise { display: none !important; }";

interface Variant {
	theme: ThemeChoice;
	width: 1440 | 390;
}

/** Whole pages: every theme kind at both widths. */
const PAGES: Variant[] = (["dark", "bright", "light-custom"] as const).flatMap((theme) => [
	{ theme, width: 1440 },
	{ theme, width: 390 },
]);
/** Dialogs, menus and forms: the kit is the same everywhere, so two variants cover them. */
const STATES: Variant[] = [
	{ theme: "dark", width: 1440 },
	{ theme: "light-custom", width: 390 },
];

interface Scene {
	name: string;
	path: string;
	variants: Variant[];
	signedIn?: boolean;
	/** Only the window, for what floats over the page. */
	viewportOnly?: boolean;
	arrange?: (world: World) => void;
	act?: (page: Page) => Promise<void>;
}

/** The game has a cost, so its page shows the cost field. */
function withCurrency(world: World): void {
	world.route("GET", /^\/me\/currency$/, () => ({ json: { balance: 250, enabled: true, entries: [], name: "Credits", total: 0 } }));
	world.route("GET", /^\/games\/[^/]+\/currency-cost$/, () => ({ json: { cost: 40, game_id: SHOWCASE_IDS.game } }));
}

const click = (page: Page, role: "button" | "menuitem" | "option" | "link" | "switch", name: string) =>
	page.getByRole(role, { name, exact: true }).first().click();

const SCENES: Scene[] = [
	{ name: "dashboard", path: "/", variants: PAGES },
	{ name: "servers", path: "/servers", variants: PAGES },
	{
		name: "servers-empty",
		path: "/servers",
		variants: PAGES,
		arrange: (world) => {
			world.servers = [];
		},
	},
	{ name: "server", path: `/servers/${SHOWCASE_IDS.server}`, variants: PAGES },
	{ name: "hosts", path: "/hosts", variants: PAGES },
	{ name: "host", path: `/hosts/${SHOWCASE_IDS.host}`, variants: PAGES },
	{ name: "games", path: "/games", variants: PAGES },
	{ name: "game-art", path: `/games/${SHOWCASE_IDS.game}`, variants: PAGES, arrange: withCurrency },
	{ name: "game-default", path: `/games/${SHOWCASE_IDS.plainGame}`, variants: PAGES },
	{ name: "admin-settings", path: "/admin/settings", variants: PAGES },
	{ name: "login", path: "/login", variants: PAGES, signedIn: false },
	{
		name: "server-menu",
		path: `/servers/${SHOWCASE_IDS.server}`,
		variants: STATES,
		viewportOnly: true,
		act: async (page) => {
			await click(page, "button", "More server actions");
			await expect(page.getByRole("menu")).toBeVisible();
		},
	},
	{
		name: "dialog-delete",
		path: `/servers/${SHOWCASE_IDS.server}`,
		variants: STATES,
		viewportOnly: true,
		act: async (page) => {
			await click(page, "button", "More server actions");
			await click(page, "menuitem", "Delete server");
			await expect(page.getByRole("alertdialog")).toBeVisible();
		},
	},
	{
		name: "dialog-reauth",
		path: `/servers/${SHOWCASE_IDS.server}`,
		variants: STATES,
		viewportOnly: true,
		arrange: (world) => world.route("PUT", /\/watch$/, () => ({ status: 401, json: world.error("unauthorized", "Sign in again") })),
		act: async (page) => {
			await click(page, "button", "Watch Survival");
			await expect(page.getByRole("dialog")).toBeVisible();
		},
	},
	{
		name: "dialog-unsaved",
		path: "/admin/settings",
		variants: STATES,
		viewportOnly: true,
		act: async (page) => {
			await click(page, "button", "Other");
			await click(page, "switch", "Currency enabled");
			await click(page, "link", "Users");
			await expect(page.getByRole("alertdialog")).toBeVisible();
		},
	},
	{
		name: "dialog-edit-game",
		path: `/games/${SHOWCASE_IDS.game}`,
		variants: STATES,
		viewportOnly: true,
		act: async (page) => {
			await click(page, "button", "Edit game");
			await expect(page.getByRole("dialog")).toBeVisible();
		},
	},
	{
		name: "toast",
		path: `/games/${SHOWCASE_IDS.game}`,
		variants: STATES,
		viewportOnly: true,
		arrange: (world) => {
			withCurrency(world);
			world.route("PUT", /^\/games\/[^/]+\/currency-cost$/, () => ({ json: { cost: 50, game_id: SHOWCASE_IDS.game } }));
		},
		act: async (page) => {
			await page.getByRole("textbox", { name: "Cost of one server (Credits)" }).fill("50");
			await click(page, "button", "Save cost");
			// A pointer over the toast stops its timer
			await page.getByRole("listitem").filter({ hasText: "Server cost saved" }).hover();
		},
	},
	{
		name: "theme-import",
		path: "/account/themes",
		variants: STATES,
		act: async (page) => {
			await page
				.locator('input[type="file"]')
				.setInputFiles({ name: "theme.json", mimeType: "application/json", buffer: Buffer.from(themeFile("Imported dusk")) });
			await expect(page.getByText("Imported dusk").first()).toBeVisible();
		},
	},
	{
		name: "grant-form",
		path: `/servers/${SHOWCASE_IDS.server}?tab=permissions`,
		variants: STATES,
		act: async (page) => {
			await page.getByRole("combobox", { name: "Grant to" }).click();
			await click(page, "option", "A user");
			await page.getByRole("textbox", { name: "User" }).fill("Gra");
			await expect(page.getByRole("button", { name: "Grady Booch" })).toBeVisible();
		},
	},
	{ name: "mfa-password", path: "/account/mfa", variants: STATES },
	{
		name: "token-permissions",
		path: "/account/security",
		variants: STATES,
		arrange: (world) => {
			world.session = { admin: true, verbs: ["server.view", "server.start", "host.view"] };
		},
		act: async (page) => {
			await expect(page.getByRole("heading", { name: "New token" })).toBeVisible();
		},
	},
	{
		name: "profile-editor",
		path: `/profiles/${SHOWCASE_IDS.profile}?tab=expert`,
		variants: STATES,
		act: async (page) => {
			await expect(page.locator(".cm-content").first()).toBeVisible();
		},
	},
];

/** Waits until nothing on the page is still loading. */
async function settle(page: Page): Promise<void> {
	await page.waitForLoadState("networkidle");
	await page.evaluate(async () => {
		for (const image of document.images) {
			image.loading = "eager";
		}
		await Promise.all([...document.images].map((image) => image.decode().catch(() => undefined)));
		await document.fonts.ready;
	});
}

/** A window as tall as the page keeps the fixed and sticky bars at its edges; a full-page capture would leave them across the content. */
async function showWholePage(page: Page, width: number): Promise<void> {
	await page.evaluate(() => window.scrollTo(0, 0));
	const height = await page.evaluate(() => document.documentElement.scrollHeight);
	await page.setViewportSize({ width, height });
	await settle(page);
}

for (const scene of SCENES) {
	for (const { theme, width } of scene.variants) {
		test(`${scene.name} ${theme} ${width}`, async ({ page }) => {
			await page.setViewportSize({ width, height: width === 1440 ? 900 : 844 });
			await page.clock.setFixedTime(NOW);
			const world = new World(page);
			world.signedIn = scene.signedIn ?? true;
			new Showcase(world).install();
			await applyTheme(page, world, theme);
			scene.arrange?.(world);
			await world.install();

			await page.goto(scene.path);
			await expect(page.locator("h1").first()).toBeVisible();
			await settle(page);
			await scene.act?.(page);
			await settle(page);

			expect(world.unhandled, "every request of the page has a mocked answer").toEqual([]);
			await page.addStyleTag({ content: HIDDEN_BACKGROUND });
			if (!scene.viewportOnly) {
				await showWholePage(page, width);
			}
			await expect(page).toHaveScreenshot(`${scene.name}-${theme}-${width}.png`, {
				// Rendering in the pinned image is repeatable, so the tolerance only absorbs stray anti-aliasing
				maxDiffPixels: 40,
				threshold: 0.05,
			});
		});
	}
}
