import AxeBuilder from "@axe-core/playwright";
import { expect, type Page, test } from "@playwright/test";
import { type A11yRoute, type A11yTheme, AUTHED_ROUTES, PUBLIC_ROUTES, SETUP_ROUTES, THEMES } from "./fixtures/a11y-routes";
import { applyTheme } from "./fixtures/appearance";
import { SHOWCASE_IDS, Showcase } from "./fixtures/showcase";
import { World } from "./fixtures/world";

const WCAG_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];
const BLOCKING = new Set(["serious", "critical"]);
const PARAMS: Record<string, string> = {
	userId: SHOWCASE_IDS.otherUser,
	roleId: SHOWCASE_IDS.role,
	gameId: SHOWCASE_IDS.game,
	profileId: SHOWCASE_IDS.profile,
	hostId: SHOWCASE_IDS.host,
	serverId: SHOWCASE_IDS.server,
};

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

interface OpenOptions {
	theme?: A11yTheme;
	signedIn?: boolean;
	setupRequired?: boolean;
}

/** A page on a mocked Gameweaver in the given theme. */
async function open(page: Page, { theme = "dark", signedIn = true, setupRequired = false }: OpenOptions = {}): Promise<World> {
	const world = new World(page);
	world.signedIn = signedIn;
	new Showcase(world).install();
	if (setupRequired) {
		world.route("GET", /^\/setup$/, () => ({ json: { required: true } }));
	}
	await applyTheme(page, world, theme);
	await world.install();
	return world;
}

async function settle(page: Page): Promise<void> {
	await page.locator("h1").first().waitFor();
	await page.waitForLoadState("networkidle");
}

function resolve(route: A11yRoute): string {
	return route.path.replace(/\{(\w+)\}/g, (match, key: string) => PARAMS[key] ?? match);
}

test.describe("a11y: routes", () => {
	for (const theme of THEMES) {
		for (const route of [...SETUP_ROUTES, ...PUBLIC_ROUTES, ...AUTHED_ROUTES]) {
			test(`${route.path} (${theme})`, async ({ page }) => {
				const world = await open(page, { theme, signedIn: route.access === "authed", setupRequired: SETUP_ROUTES.includes(route) });
				await page.goto(resolve(route));
				await settle(page);
				await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
				expect(world.unhandled, "every request of the page has a mocked answer").toEqual([]);
				await expectNoBlockingViolations(page, `${route.path} ${theme}`);
				// Closed sections are not scanned, so pages that have them are scanned again with all of them open
				const expand = page.getByRole("button", { name: "Expand all" });
				if ((await expand.count()) > 0) {
					await expand.click();
					await expectNoBlockingViolations(page, `${route.path} ${theme} with every section open`);
				}
			});
		}
	}
});

test.describe("a11y: Gamer Mode", () => {
	for (const theme of ["dark", "bright"] as const) {
		test(`the dashboard (${theme})`, async ({ page }) => {
			const world = new World(page);
			new Showcase(world).install();
			await applyTheme(page, world, theme, { gamer: true });
			await world.install();
			await page.goto("/");
			await settle(page);
			await expect(page.locator("html")).toHaveAttribute("data-gamer", "");
			await expectNoBlockingViolations(page, `/ ${theme} with Gamer Mode`);
		});
	}
});

test.describe("a11y: keyboard pass", () => {
	/** Whether the focused element is inside the open dialog. */
	const focusInDialog = (page: Page) => page.evaluate(() => document.querySelector('[role="dialog"]')?.contains(document.activeElement) ?? false);

	test("login: fields are reached in order and Enter submits", async ({ page: login }) => {
		const world = await open(login, { signedIn: false });
		world.route("POST", /^\/auth\/login$/, () => ({ status: 401, json: world.error("unauthorized", "Wrong username or password") }));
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
	});

	test("dialog: focus is trapped, Escape closes and focus returns to the trigger", async ({ page }) => {
		await open(page);
		await page.goto("/hosts");
		const trigger = page.getByRole("button", { name: "Add host" }).first();
		await trigger.focus();
		await page.keyboard.press("Enter");
		await expect(page.getByRole("dialog")).toBeVisible();
		for (let step = 0; step < 15; step += 1) {
			await page.keyboard.press("Tab");
			expect(await focusInDialog(page)).toBe(true);
		}
		await page.keyboard.press("Escape");
		await expect(page.getByRole("dialog")).toBeHidden();
		await expect(trigger).toBeFocused();
	});

	test("data table: the sort button works from the keyboard", async ({ page }) => {
		await open(page);
		await page.goto("/servers");
		const header = page.getByRole("columnheader", { name: /Name/ });
		await header.getByRole("button").focus();
		const before = await header.getAttribute("aria-sort");
		await page.keyboard.press("Enter");
		await expect.poll(() => header.getAttribute("aria-sort")).not.toBe(before);
	});

	test("server detail: arrow keys move between tabs", async ({ page }) => {
		await open(page);
		await page.goto(`/servers/${SHOWCASE_IDS.server}`);
		const tabs = page.getByRole("tablist").first().getByRole("tab");
		await expect(tabs.first()).toBeVisible();
		await tabs.first().focus();
		await page.keyboard.press("ArrowRight");
		await expect(tabs.nth(1)).toBeFocused();
		await expect(tabs.nth(1)).toHaveAttribute("aria-selected", "true");
		await page.keyboard.press("Home");
		await expect(tabs.first()).toBeFocused();
	});

	test("create wizard: every step is reachable without a trap", async ({ page }) => {
		await open(page);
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

	test("mobile navigation: opens and closes from the keyboard", async ({ page }) => {
		await open(page);
		await page.setViewportSize({ width: 390, height: 800 });
		await page.goto("/");
		const trigger = page.getByRole("button", { name: "Open navigation" });
		await trigger.focus();
		await page.keyboard.press("Enter");
		await expect(page.getByRole("dialog")).toBeVisible();
		expect(await focusInDialog(page)).toBe(true);
		await page.keyboard.press("Escape");
		await expect(page.getByRole("dialog")).toBeHidden();
		await expect(trigger).toBeFocused();
	});

	test("touch breakpoint: header controls are at least 44px", async ({ page }) => {
		await open(page);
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
		test(`focus is visible with a 2px outline (${theme})`, async ({ page }) => {
			await page.setViewportSize({ width: 1280, height: 800 });
			await open(page, { theme });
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
