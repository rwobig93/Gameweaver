import { mkdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { type Browser, type BrowserContext, type BrowserContextOptions, expect, type Locator, type Page, test } from "@playwright/test";
import { SmokeApi, SmtpStub, verifySmtp } from "./fixtures/smoke";

/**
 * Takes the documentation screenshots against a server that `scripts/screenshots.sh` seeded with `gw-server demo seed`.
 * Pages are captured in the Dark theme at 1440x900 unless a test says otherwise; the images land in docs/images/screenshots.
 */

const HERE = dirname(fileURLToPath(import.meta.url));
const OUT = join(HERE, "..", "..", "docs", "images", "screenshots");
const CREDENTIALS_FILE = process.env.GW_DEMO_CREDENTIALS;
const DESKTOP = { width: 1440, height: 900 };
/** The highest a desktop window gets to show a card in full. */
const TALLEST = 1900;
/** Space the fixed app bar takes, with a gap below it. */
const APP_BAR = 64;
const PHONE = { width: 390, height: 844 };

interface Account {
	username: string;
	password: string;
}

interface Credentials {
	admin: Account;
	member: Account;
	/** The time the demo data is relative to. */
	anchor: string;
}

function credentials(): Credentials {
	if (!CREDENTIALS_FILE) {
		throw new Error("GW_DEMO_CREDENTIALS must name the credentials file written by `gw-server demo seed`; run `bash scripts/screenshots.sh`");
	}
	return JSON.parse(readFileSync(CREDENTIALS_FILE, "utf8")) as Credentials;
}

/** Opens browser windows on the demo server and photographs them. */
class Studio {
	private readonly contexts: BrowserContext[] = [];

	public constructor(
		private readonly browser: Browser,
		private readonly anchor: Date,
	) {}

	/** A window whose clock stands still at the time the demo data is relative to. */
	public async open(options: BrowserContextOptions = {}): Promise<Page> {
		const context = await this.browser.newContext({
			viewport: DESKTOP,
			reducedMotion: "reduce",
			colorScheme: "dark",
			locale: "en-US",
			timezoneId: "UTC",
			...options,
		});
		this.contexts.push(context);
		await context.clock.setFixedTime(this.anchor);
		return context.newPage();
	}

	/** Waits until the page shows everything it loads: data, pictures and fonts. */
	private async settle(page: Page): Promise<void> {
		await page.waitForLoadState("networkidle");
		// A dialog may wait for the reader with a spinner of its own
		await expect(page.locator('main :is([class*="skeleton"], [class*="spinner"])')).toHaveCount(0);
		await page.evaluate(async () => {
			for (const image of document.images) {
				image.loading = "eager";
			}
			await Promise.all([...document.images].map((image) => image.decode()));
			await document.fonts.ready;
		});
		await expect(page.locator('[class*="toast"]')).toHaveCount(0);
	}

	/**
	 * Positions in the page at which the lower edge of the picture crosses no card, row, control or picture; the last one is the end of the page.
	 * An action bar that sticks to the lower edge counts as part of that edge, so it hides nothing either.
	 */
	private async cleanEdges(page: Page): Promise<number[]> {
		return page.evaluate((shortest) => {
			const all = [...document.querySelectorAll("main *")];
			const bar = all.find((element) => {
				const { position, bottom } = getComputedStyle(element);
				return position === "sticky" && bottom !== "auto";
			});
			const covered = bar ? bar.getBoundingClientRect().height + 2 * Number.parseFloat(getComputedStyle(bar).bottom) : 0;
			const framed = all.filter((element) => {
				const { position, borderBottomWidth } = getComputedStyle(element);
				return (
					position !== "fixed" && !bar?.contains(element) && (Number.parseFloat(borderBottomWidth) > 0 || element.matches("button, img, svg, tr, li"))
				);
			});
			const boxes = framed.map((element) => element.getBoundingClientRect()).filter((box) => box.width > 0 && box.height > 0);
			const end = document.documentElement.scrollHeight;
			const edges: number[] = [];
			let start: number | null = null;
			for (let y = Math.min(end, window.scrollY + shortest); y <= end; y++) {
				const edge = y === end ? end : y - covered;
				const clear = !boxes.some((box) => box.top + window.scrollY < edge && box.bottom + window.scrollY > edge);
				if (clear) {
					start ??= y;
				}
				if (start !== null && (!clear || y === end)) {
					edges.push(y === end ? end : Math.round((start + y) / 2));
					start = null;
				}
			}
			return edges;
		}, DESKTOP.height);
	}

	/** Puts `from`, or the start of the page, right below the app bar. */
	private async scroll(page: Page, from: Locator | undefined): Promise<void> {
		await (from ?? page.locator("html")).evaluate((element, bar) => {
			window.scrollTo(0, element.getBoundingClientRect().top + window.scrollY - bar);
		}, APP_BAR);
	}

	/** Makes the window as high as a dialog or the page needs, so that the picture ends between two cards. */
	private async frame(page: Page): Promise<void> {
		const dialog = page.getByRole("dialog");
		let height: number;
		if (await dialog.isVisible()) {
			height = await dialog.evaluate((element) => element.scrollHeight + 2 * element.getBoundingClientRect().top);
		} else {
			const top = await page.evaluate(() => window.scrollY);
			height = ((await this.cleanEdges(page))[0] ?? 0) - top;
		}
		expect(height, "the content does not fit in a picture").toBeLessThanOrEqual(TALLEST);
		await page.setViewportSize({ width: DESKTOP.width, height: Math.max(height, DESKTOP.height) });
	}

	/** Photographs the window, on desktops fitted to its content; `from` scrolls to an element first. */
	public async shoot(page: Page, name: string, { fit = true, from }: { fit?: boolean; from?: Locator } = {}): Promise<void> {
		// Nothing shows its hover state
		await page.mouse.move(0, 0);
		await this.settle(page);
		await this.scroll(page, from);
		if (fit) {
			await this.frame(page);
			await this.settle(page);
		}
		await page.screenshot({ path: join(OUT, `${name}.png`), animations: "disabled", caret: "hide" });
		if (fit) {
			await page.setViewportSize(DESKTOP);
		}
	}

	public async close(): Promise<void> {
		for (const context of this.contexts) {
			await context.close();
		}
	}
}

/** Ids of the demo rows the pages are opened with. */
interface Seeded {
	server: string;
	/** A server whose game has few settings, so its form fits in one picture. */
	compact: string;
	host: string;
	game: string;
	profile: string;
}

async function idOf(api: SmokeApi, path: string, pick: (item: Record<string, unknown>) => boolean): Promise<string> {
	const { body } = await api.call<{ items: Record<string, unknown>[] } | Record<string, unknown>[]>("GET", `/api/v1${path}`);
	const id = (Array.isArray(body) ? body : body.items).find(pick)?.id;
	if (typeof id !== "string") {
		throw new Error(`no matching item at ${path}`);
	}
	return id;
}

type Session = Awaited<ReturnType<BrowserContext["storageState"]>>;

/** The signed-in state of `api`, for windows to start with. */
async function sessionOf(browser: Browser, api: SmokeApi): Promise<Session> {
	const context = await api.browserContext(browser);
	const state = await context.storageState();
	await context.close();
	return state;
}

const named = (name: string) => (item: Record<string, unknown>) => item.name === name;
const heading = (page: Page, name: string | RegExp, level = 1) => page.getByRole("heading", { name, level });

test.describe("documentation screenshots", () => {
	let admin: SmokeApi;
	let stub: SmtpStub;
	let studio: Studio;
	let session: Session;
	let memberSession: Session;
	let page: Page;
	let seeded: Seeded;

	const openServer = async (tab: string) => {
		await page.goto(`/servers/${seeded.server}?tab=${tab}`);
		await expect(page.getByRole("tab", { selected: true })).toBeVisible();
		// The host reports the player count every few seconds
		await expect(page.getByText("4 of 20").first()).toBeVisible();
	};

	test.beforeAll(async ({ browser }) => {
		mkdirSync(OUT, { recursive: true });
		const { admin: account, member, anchor } = credentials();
		admin = await SmokeApi.signIn(account.username, account.password);
		stub = new SmtpStub();
		await verifySmtp(admin, await stub.start());
		await expect
			.poll(
				async () => (await admin.call<{ items: { status: string }[] }>("GET", "/api/v1/hosts")).body.items.filter((h) => h.status === "online").length,
			)
			.toBe(3);
		session = await sessionOf(browser, admin);
		const own = await SmokeApi.signIn(member.username, member.password);
		memberSession = await sessionOf(browser, own);
		await own.dispose();
		const game = await idOf(admin, "/games?q=Minecraft", (item) => item.slug === "minecraft-java");
		seeded = {
			server: await idOf(admin, "/servers", named("Survival World")),
			compact: await idOf(admin, "/servers", named("Stone Keep")),
			host: await idOf(admin, "/hosts", named("Rack 1")),
			game,
			profile: await idOf(admin, "/profiles", (item) => item.game_id === game && item.kind === "default"),
		};
		studio = new Studio(browser, new Date(anchor));
		page = await studio.open({ storageState: session });
	});

	test.afterAll(async () => {
		await studio?.close();
		await stub?.stop();
		await admin?.dispose();
	});

	test("overview-dashboard", async () => {
		await page.goto("/");
		await expect(heading(page, "Dashboard")).toBeVisible();
		await studio.shoot(page, "overview-dashboard");
	});

	test("overview-server", async () => {
		await openServer("overview");
		await studio.shoot(page, "overview-server");
	});

	test("overview-console", async () => {
		await openServer("console");
		await expect(page.getByText("Automatic saving is now enabled").first()).toBeVisible();
		await studio.shoot(page, "overview-console");
	});

	test("overview-light", async () => {
		const bright = await studio.open({ storageState: session, colorScheme: "light" });
		await bright.goto("/");
		await expect(heading(bright, "Dashboard")).toBeVisible();
		await studio.shoot(bright, "overview-light");
	});

	test("user-sign-in", async () => {
		const visitor = await studio.open();
		await visitor.goto("/login");
		await expect(visitor.getByRole("button", { name: "Sign in" })).toBeVisible();
		await studio.shoot(visitor, "user-sign-in");
	});

	test("user-dashboard", async () => {
		const own = await studio.open({ storageState: memberSession });
		await own.goto("/");
		await expect(own.getByText("Creative Build").first()).toBeVisible();
		await studio.shoot(own, "user-dashboard");
	});

	test("user-dashboard-phone", async () => {
		const phone = await studio.open({ storageState: memberSession, viewport: PHONE, isMobile: true, hasTouch: true });
		await phone.goto("/");
		await expect(phone.getByText("Creative Build").first()).toBeVisible();
		await studio.shoot(phone, "user-dashboard-phone", { fit: false, from: phone.getByRole("region", { name: "Favorites" }) });
	});

	test("user-servers", async () => {
		await page.goto("/servers");
		await expect(page.getByText("Survival World").first()).toBeVisible();
		await studio.shoot(page, "user-servers");
	});

	test("user-create-review", async () => {
		const next = page.getByRole("button", { name: "Next" });
		await page.goto("/servers/new");
		await page.getByRole("radio", { name: /Minecraft/ }).check();
		await next.click();
		await page.getByRole("radio", { name: /Rack 2/ }).check();
		await next.click();
		await page.getByRole("textbox", { name: "Max players" }).fill("12");
		await page.getByRole("textbox", { name: "Memory limit" }).fill("4096");
		await page.getByRole("textbox", { name: "Initial memory" }).fill("1024");
		await next.click();
		await page.getByRole("textbox", { name: "Server name" }).fill("Weekend Build");
		await next.click();
		await page.getByRole("checkbox", { name: /license agreement/ }).check();
		await studio.shoot(page, "user-create-review");
	});

	test("user-server-config", async () => {
		await page.goto(`/servers/${seeded.compact}?tab=config`);
		await expect(page.getByRole("textbox", { name: "Difficulty" })).toHaveValue("hard");
		await studio.shoot(page, "user-server-config");
	});

	test("user-server-metrics", async () => {
		await openServer("metrics");
		await studio.shoot(page, "user-server-metrics");
	});

	test("user-files", async () => {
		await openServer("files");
		await page.getByRole("button", { name: /^server\.properties/ }).click();
		await expect(page.getByText("view-distance=12")).toBeVisible();
		await studio.shoot(page, "user-files");
	});

	test("user-backups", async () => {
		await openServer("backups");
		await studio.shoot(page, "user-backups");
	});

	test("user-themes", async () => {
		const own = await studio.open({ storageState: memberSession });
		await own.goto("/account/themes");
		await own.getByRole("button", { name: "Harbor Night", exact: true }).click();
		await expect(heading(own, "Custom themes", 2)).toBeVisible();
		await studio.shoot(own, "user-themes");
	});

	test("admin-hosts", async () => {
		await page.goto("/hosts");
		await page.getByRole("button", { name: "Grid" }).click();
		await expect(page.getByText("Rack 1").first()).toBeVisible();
		await studio.shoot(page, "admin-hosts");
	});

	test("admin-add-host", async () => {
		const own = await studio.open({ storageState: session });
		await own.goto("/hosts");
		await own.getByRole("button", { name: "Add host" }).first().click();
		await own.getByRole("textbox", { name: "Name" }).fill("Attic Server");
		const created = own.waitForResponse((response) => response.request().method() === "POST" && response.url().endsWith("/hosts/enrollments"));
		await own.getByRole("button", { name: "Create token" }).click();
		const { expires_at: expiresAt } = (await (await created).json()) as { expires_at: string };
		// The rest of the token's lifetime depends on when this runs
		await own.clock.setFixedTime(Date.parse(expiresAt) - 29.5 * 60_000);
		await expect(own.getByText("Token expires in 29:30")).toBeVisible();
		await studio.shoot(own, "admin-add-host");
	});

	test("admin-host-detail", async () => {
		await page.goto(`/hosts/${seeded.host}`);
		await expect(heading(page, "Rack 1")).toBeVisible();
		await studio.shoot(page, "admin-host-detail");
	});

	test("admin-games", async () => {
		await page.goto("/games");
		await expect(page.getByText("Stonehaven").first()).toBeVisible();
		await studio.shoot(page, "admin-games");
	});

	test("admin-version-files", async () => {
		await page.goto(`/games/${seeded.game}`);
		await page.getByRole("button", { name: "Manage version files" }).click();
		await expect(page.getByRole("dialog")).toBeVisible();
		await studio.shoot(page, "admin-version-files");
	});

	test("admin-profile", async () => {
		await page.goto(`/profiles/${seeded.profile}`);
		await expect(page.getByRole("tab", { name: "Config" })).toBeVisible();
		await studio.shoot(page, "admin-profile");
	});

	test("admin-users", async () => {
		await page.goto("/admin/users");
		await expect(page.getByText("alex.morgan").first()).toBeVisible();
		await studio.shoot(page, "admin-users");
	});

	test("admin-roles", async () => {
		await page.goto("/admin/roles");
		await expect(page.getByRole("link", { name: "Event Host" })).toBeVisible();
		await studio.shoot(page, "admin-roles");
	});

	test("admin-updates", async () => {
		await page.goto("/admin/updates");
		await page.getByRole("button", { name: "Expand all" }).click();
		await expect(heading(page, "Update check", 2)).toBeVisible();
		await studio.shoot(page, "admin-updates");
	});

	test("admin-audit", async () => {
		await page.goto("/admin/audit?actor=alex.morgan&action=setting.update");
		await expect(page.getByRole("cell", { name: "setting security.autoblock.threshold", exact: true })).toBeVisible();
		await page
			.getByRole("row", { name: /security\.autoblock\.threshold/ })
			.getByRole("button", { name: "Open" })
			.click();
		await expect(page.getByRole("dialog").getByText("Before")).toBeVisible();
		await studio.shoot(page, "admin-audit");
	});

	test("admin-settings", async () => {
		await page.goto("/admin/settings");
		await page.getByRole("button", { name: "General", exact: true }).click();
		await expect(heading(page, "General", 2)).toBeVisible();
		await studio.shoot(page, "admin-settings");
	});
});
