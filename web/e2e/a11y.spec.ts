import { readFileSync } from "node:fs";
import { join } from "node:path";
import AxeBuilder from "@axe-core/playwright";
import { type Browser, type BrowserContext, expect, type Page, test } from "@playwright/test";
import { A11yMocks } from "./fixtures/a11y-mocks";
import { type A11yRoute, type A11yTheme, AUTHED_ROUTES, PUBLIC_ROUTES, SETUP_ROUTES, THEMES } from "./fixtures/a11y-routes";

const DATA_DIR = process.env.GW_SMOKE_DATA_DIR;
const USERNAME = "a11y-admin";
const EMAIL = "a11y-admin@example.test";
// Generated per run so no credential-shaped literal lives in the repository
const PASSWORD = `${crypto.randomUUID()}-${crypto.randomUUID()}`;
const WCAG_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];
const BLOCKING = new Set(["serious", "critical"]);

interface Seeded {
	userId: string;
	roleId: string;
	gameId: string;
	profileId: string;
	hostId: string;
	serverId: string;
}

/** Runs axe on the current page and fails on serious or critical violations; lesser ones are attached to the report. */
async function expectNoBlockingViolations(page: Page, label: string): Promise<void> {
	const results = await new AxeBuilder({ page }).withTags(WCAG_TAGS).analyze();
	const detail = (node: (typeof results.violations)[number]["nodes"][number]): string => {
		const data = node.any.find((check) => check.id === "color-contrast")?.data as
			| { fgColor?: string; bgColor?: string; contrastRatio?: number }
			| undefined;
		const colors = data ? ` [${data.fgColor} on ${data.bgColor} = ${data.contrastRatio}]` : "";
		return `${node.target.join(" ")}${colors}`;
	};
	const summarize = (list: typeof results.violations) =>
		list.map((v) => `${v.impact} ${v.id}: ${v.nodes.length} node(s): ${v.nodes.slice(0, 3).map(detail).join(" | ")}`);
	const blocking = results.violations.filter((v) => BLOCKING.has(v.impact ?? ""));
	const minor = results.violations.filter((v) => !BLOCKING.has(v.impact ?? ""));
	if (minor.length > 0) {
		test.info().annotations.push({ type: `axe minor ${label}`, description: summarize(minor).join("\n") });
	}
	expect(summarize(blocking), `${label} has serious or critical violations`).toEqual([]);
}

/** Saves the theme on the account and in this browser, so signed-in and public layouts agree. */
async function chooseTheme(page: Page, theme: A11yTheme): Promise<void> {
	const session = (await (await page.request.get("/api/v1/session")).json()) as { csrf: { header: string; value: string } };
	const saved = await page.request.patch("/api/v1/me/preferences", { data: { theme }, headers: { [session.csrf.header]: session.csrf.value } });
	expect(saved.ok()).toBe(true);
	await page.goto("/account/themes");
	await page.evaluate((id) => window.localStorage.setItem("gw.theme", id), theme);
}

async function settle(page: Page): Promise<void> {
	await page.waitForLoadState("networkidle", { timeout: 15_000 }).catch(() => undefined);
	await page
		.locator("h1")
		.first()
		.waitFor({ timeout: 10_000 })
		.catch(() => undefined);
}

function resolve(route: A11yRoute, seeded: Seeded): string {
	return route.path.replace(/\{(\w+)\}/g, (_, key: keyof Seeded) => seeded[key]);
}

async function publicContext(browser: Browser, theme: A11yTheme): Promise<BrowserContext> {
	const context = await browser.newContext();
	await context.addInitScript((id) => window.localStorage.setItem("gw.theme", id), theme);
	return context;
}

test.describe("a11y: first-run setup", () => {
	for (const theme of THEMES) {
		for (const route of SETUP_ROUTES) {
			test(`${route.path} (${theme})`, async ({ browser }) => {
				const context = await publicContext(browser, theme);
				const page = await context.newPage();
				await page.goto(route.path);
				await settle(page);
				await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
				await expectNoBlockingViolations(page, `${route.path} ${theme}`);
				await context.close();
			});
		}
	}
});

test.describe("a11y: public routes", () => {
	test.beforeAll(async ({ browser }) => {
		const token = readFileSync(join(DATA_DIR ?? "", "setup-token"), "utf8").trim();
		const context = await browser.newContext();
		const page = await context.newPage();
		await page.goto("/setup");
		await page.getByLabel("Setup token").fill(token);
		await page.getByLabel("Admin username").fill(USERNAME);
		await page.getByLabel("Email").fill(EMAIL);
		await page.getByLabel("Password", { exact: true }).fill(PASSWORD);
		await page.getByRole("button", { name: "Create admin account" }).click();
		await page.getByRole("button", { name: "Do this later" }).click();
		await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
		await context.storageState({ path: join(DATA_DIR ?? "", "..", "a11y-state.json") });
		await context.close();
	});

	for (const theme of THEMES) {
		for (const route of PUBLIC_ROUTES) {
			test(`${route.path} (${theme})`, async ({ browser }) => {
				const context = await publicContext(browser, theme);
				const page = await context.newPage();
				await page.goto(route.path);
				await settle(page);
				await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
				await expectNoBlockingViolations(page, `${route.path} ${theme}`);
				await context.close();
			});
		}
	}
});

test.describe("a11y: authenticated routes", () => {
	let context: BrowserContext;
	let page: Page;
	let seeded: Seeded;

	test.beforeAll(async ({ browser }) => {
		context = await browser.newContext({ storageState: join(DATA_DIR ?? "", "..", "a11y-state.json") });
		page = await context.newPage();
		const session = (await (await page.request.get("/api/v1/session")).json()) as { user: { id: string } };
		const first = async (url: string, key = "id"): Promise<string> => {
			const body = (await (await page.request.get(url)).json()) as { items?: Record<string, string>[] };
			return body.items?.[0]?.[key] ?? "unknown";
		};
		const mocks = new A11yMocks();
		const gameId = await first("/api/v1/games");
		await mocks.install(page, gameId);
		seeded = {
			userId: session.user.id,
			roleId: await first("/api/v1/roles"),
			gameId,
			profileId: await first("/api/v1/profiles"),
			hostId: mocks.hostId,
			serverId: mocks.serverId,
		};
	});

	test.afterAll(async () => {
		await context.close();
	});

	for (const theme of THEMES) {
		test.describe(theme, () => {
			test.beforeAll(async () => {
				await chooseTheme(page, theme);
			});

			for (const route of AUTHED_ROUTES) {
				test(`${route.path} (${theme})`, async () => {
					await page.goto(resolve(route, seeded));
					await settle(page);
					await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
					await expectNoBlockingViolations(page, `${route.path} ${theme}`);
				});
			}
		});
	}
});

test.describe("a11y: keyboard pass", () => {
	let context: BrowserContext;
	let page: Page;
	let mocks: A11yMocks;

	test.beforeAll(async ({ browser }) => {
		context = await browser.newContext({ storageState: join(DATA_DIR ?? "", "..", "a11y-state.json") });
		page = await context.newPage();
		mocks = new A11yMocks();
		const games = (await (await page.request.get("/api/v1/games")).json()) as { items: { id: string }[] };
		await mocks.install(page, games.items[0]?.id ?? "unknown");
		await chooseTheme(page, "dark");
	});

	test.afterAll(async () => {
		await context.close();
	});

	/** Whether the focused element is inside the open dialog. */
	const focusInDialog = () => page.evaluate(() => document.querySelector('[role="dialog"]')?.contains(document.activeElement) ?? false);

	test("login: fields are reached in order and Enter submits", async ({ browser }) => {
		const fresh = await browser.newContext();
		const login = await fresh.newPage();
		await login.goto("/login");
		await login.getByRole("heading", { level: 1 }).waitFor();
		await login.keyboard.press("Tab");
		await expect(login.getByRole("link", { name: "Skip to main content" })).toBeFocused();
		await login.keyboard.press("Tab");
		await expect(login.getByLabel("Username")).toBeFocused();
		await login.keyboard.type("nobody");
		await login.keyboard.press("Tab");
		await expect(login.getByLabel("Password", { exact: true })).toBeFocused();
		await login.keyboard.type("not-the-password");
		const attempt = login.waitForResponse((response) => response.url().endsWith("/api/v1/auth/login"));
		await login.keyboard.press("Enter");
		await attempt;
		await fresh.close();
	});

	test("dialog: focus is trapped, Escape closes and focus returns to the trigger", async () => {
		await page.goto("/hosts");
		const trigger = page.getByRole("button", { name: "Add host" }).first();
		await trigger.focus();
		await page.keyboard.press("Enter");
		await expect(page.getByRole("dialog")).toBeVisible();
		for (let step = 0; step < 15; step += 1) {
			await page.keyboard.press("Tab");
			expect(await focusInDialog()).toBe(true);
		}
		await page.keyboard.press("Escape");
		await expect(page.getByRole("dialog")).toBeHidden();
		await expect(trigger).toBeFocused();
	});

	test("data table: the sort button works from the keyboard", async () => {
		await page.goto("/servers");
		const header = page.getByRole("columnheader", { name: /Name/ });
		await header.getByRole("button").focus();
		const before = await header.getAttribute("aria-sort");
		await page.keyboard.press("Enter");
		await expect.poll(() => header.getAttribute("aria-sort")).not.toBe(before);
	});

	test("server detail: arrow keys move between tabs", async () => {
		await page.goto(`/servers/${mocks.serverId}`);
		const tabs = page.getByRole("tablist").first().getByRole("tab");
		await expect(tabs.first()).toBeVisible();
		await tabs.first().focus();
		await page.keyboard.press("ArrowRight");
		await expect(tabs.nth(1)).toBeFocused();
		await expect(tabs.nth(1)).toHaveAttribute("aria-selected", "true");
		await page.keyboard.press("Home");
		await expect(tabs.first()).toBeFocused();
	});

	test("create wizard: every step is reachable without a trap", async () => {
		await page.goto("/servers/new");
		await page.getByRole("heading", { level: 1 }).waitFor();
		const seen = new Set<string>();
		for (let step = 0; step < 80; step += 1) {
			await page.keyboard.press("Tab");
			const key = await page.evaluate(() => {
				const el = document.activeElement;
				return el && el !== document.body ? `${el.tagName}:${el.getAttribute("aria-label") ?? el.textContent?.slice(0, 20) ?? ""}` : "";
			});
			if (key === "") {
				// Focus left the document after its last control; the next Tab starts over
				break;
			}
			seen.add(key);
		}
		expect(seen.size, "the wizard has several tab stops before focus leaves the page").toBeGreaterThan(3);
	});

	test("mobile navigation: opens and closes from the keyboard", async () => {
		await page.setViewportSize({ width: 390, height: 800 });
		await page.goto("/");
		const open = page.getByRole("button", { name: "Open navigation" });
		await open.focus();
		await page.keyboard.press("Enter");
		await expect(page.getByRole("dialog")).toBeVisible();
		expect(await focusInDialog()).toBe(true);
		await page.keyboard.press("Escape");
		await expect(page.getByRole("dialog")).toBeHidden();
		await expect(open).toBeFocused();
	});

	test("touch breakpoint: header controls are at least 44px", async () => {
		await page.setViewportSize({ width: 390, height: 800 });
		await page.goto("/");
		const small = await page
			.locator("header button, header a")
			.evaluateAll((nodes) =>
				nodes
					.map((node) => ({ name: node.getAttribute("aria-label") ?? node.textContent ?? "", ...node.getBoundingClientRect().toJSON() }))
					.filter((box) => box.width < 44 || box.height < 44),
			);
		expect(small).toEqual([]);
	});

	for (const theme of THEMES) {
		test(`focus is visible with a 2px outline (${theme})`, async () => {
			await page.setViewportSize({ width: 1280, height: 800 });
			await chooseTheme(page, theme);
			await page.goto("/servers");
			await settle(page);
			await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
			for (let step = 0; step < 6; step += 1) {
				await page.keyboard.press("Tab");
				await expect(page.locator("body")).not.toBeFocused();
				const outline = await page.evaluate(() => {
					const style = getComputedStyle(document.activeElement as Element);
					const el = document.activeElement as Element;
					return {
						target: `${el.tagName}.${el.className}#${el.id}`,
						style: style.outlineStyle,
						width: Number.parseFloat(style.outlineWidth),
						shadow: style.boxShadow,
					};
				});
				expect(outline.style !== "none" && outline.width >= 2, `no 2px outline on tab stop ${step + 1}: ${JSON.stringify(outline)}`).toBe(true);
			}
		});
	}
});
