import { expect, type Locator, type Page, test } from "@playwright/test";
import { applyTheme, type ThemeChoice } from "./fixtures/appearance";
import { IDS, World } from "./fixtures/world";

// Headless Chromium hides scrollbars unless told otherwise, and the shifts under test only happen beside a real one
test.use({ launchOptions: { ignoreDefaultArgs: ["--hide-scrollbars"] } });

/** Where the dot field and the page column sit; `main` grows downward, so only its horizontal place counts. */
async function placement(page: Page) {
	return page.evaluate(() => {
		const field = document.querySelector(".background-perlin-noise") as HTMLElement;
		const box = field.getBoundingClientRect();
		const column = (document.querySelector("main") as HTMLElement).getBoundingClientRect();
		return {
			field: { x: box.x, y: box.y, width: box.width, height: box.height, mask: getComputedStyle(field).maskPosition },
			column: { x: column.x, width: column.width },
		};
	});
}

test.describe("background", () => {
	test("neither the field nor the page column moves when the page grows or a dialog opens", async ({ page }) => {
		await page.setViewportSize({ width: 1280, height: 900 });
		await page.emulateMedia({ reducedMotion: "reduce" });
		await new World(page).install();
		await page.goto("/hosts");
		const trigger = page.getByRole("button", { name: "Add host" }).first();
		await expect(trigger).toBeVisible();
		expect(await page.evaluate(() => document.documentElement.scrollHeight <= window.innerHeight)).toBe(true);
		const before = await placement(page);

		await page.evaluate(() => {
			const lines = Array.from({ length: 200 }, () => document.createElement("br"));
			document.querySelector("main")?.append(...lines);
		});
		// Fails when the browser hides scrollbars, which would let every comparison below pass
		expect(await page.evaluate(() => window.innerWidth - document.documentElement.clientWidth)).toBeGreaterThan(0);
		expect(await placement(page)).toEqual(before);

		await trigger.click();
		await expect(page.getByRole("dialog")).toBeVisible();
		await expect(page.locator("body")).toHaveAttribute("data-scroll-locked", /.+/);
		expect(await placement(page)).toEqual(before);
	});

	const OPACITY: [ThemeChoice, string][] = [
		["dark", "1"],
		["darker", "1"],
		["hackerman", "1"],
		["bright", "0.6"],
		["light-custom", "0.6"],
	];

	for (const [theme, opacity] of OPACITY) {
		test(`draws the field at opacity ${opacity} in the ${theme} theme`, async ({ page }) => {
			const world = new World(page);
			await applyTheme(page, world, theme);
			await world.install();
			await page.goto("/");
			await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
			await expect(page.locator(".background-perlin-noise")).toHaveCSS("opacity", opacity);
		});
	}
});

const INFINITE = "document.getAnimations().filter((a) => a.effect?.getComputedTiming().iterations === Infinity && a.playState === 'running').length";

test.describe("Gamer Mode", () => {
	const CRASHED = "00000000-0000-4000-8000-0000000000b2";

	async function dashboard(page: Page, theme: ThemeChoice = "dark"): Promise<World> {
		const world = new World(page);
		world.servers.push(world.makeServer("Broken", "crashed", CRASHED));
		await applyTheme(page, world, theme);
		await world.install();
		await page.goto("/");
		await expect(page.getByRole("heading", { name: "Your servers" })).toBeVisible();
		return world;
	}

	async function flip(page: Page): Promise<void> {
		await page.getByRole("button", { name: /Account and settings for/ }).click();
		await page.getByRole("switch", { name: "Gamer Mode" }).click();
		await page.keyboard.press("Escape");
		await expect(page.getByRole("dialog")).toHaveCount(0);
	}

	const card = (page: Page, name: string) =>
		page
			.locator("div[data-running], div.border-status-error")
			.filter({ has: page.getByRole("link", { name }) })
			.first();
	const heading = (page: Page) => page.getByRole("heading", { name: "Your servers" });
	const tile = (page: Page) => page.getByRole("list", { name: "Summary" }).getByRole("link").first();

	/** What the browser draws for the element, its ring and halo, and its title. */
	const look = (target: Locator) =>
		target.evaluate((element) => {
			const pick = (node: Element, pseudo?: string) => {
				const style = getComputedStyle(node, pseudo);
				return (
					[style.backgroundImage, style.animationName, style.inset, style.borderColor, style.webkitTextFillColor]
						.join("|")
						// A moving ring is at another angle on every read
						.replace(/from [\d.]+deg/g, "from Xdeg")
				);
			};
			const text = element.querySelector("h2 span, h3 span");
			return { before: pick(element, "::before"), after: pick(element, "::after"), text: text ? pick(text) : "" };
		});

	test("the switch in the avatar panel changes running cards, headings and tiles, and back", async ({ page }) => {
		await dashboard(page);
		const running = card(page, "Survival").first();
		const head = heading(page).locator("..");
		const targets = { running, head, tile: tile(page), crashed: card(page, "Broken") };
		const read = async () => ({
			running: await look(targets.running),
			head: await look(targets.head),
			tile: await look(targets.tile),
			crashed: await look(targets.crashed),
		});
		const off = await read();

		await flip(page);
		const on = await read();
		expect(on.running.before).toContain("conic-gradient(from Xdeg, rgb(255, 0, 0)");
		expect(on.running.before).toContain("rainbow-rotate|-2px");
		expect(on.running.text).toContain("linear-gradient");
		expect(on.running.text).toContain("rgba(0, 0, 0, 0)");
		expect(on.head.after).toContain("conic-gradient");
		expect(on.head.text).toContain("linear-gradient");
		expect(on.tile.after).toContain("conic-gradient");
		expect(on.crashed).toEqual(off.crashed);
		// The status label never turns into a rainbow
		await expect(running.locator("h3 ~ *").first()).not.toHaveCSS("-webkit-text-fill-color", "rgba(0, 0, 0, 0)");
		await expect(page.getByText("Gameweaver", { exact: true })).toHaveCSS("animation-name", "rainbow-text");

		await flip(page);
		expect(await read()).toEqual(off);
	});

	test("tiles move only under the pointer, and reduced motion keeps the colors still", async ({ page }) => {
		await page.emulateMedia({ reducedMotion: "no-preference" });
		await dashboard(page);
		await flip(page);
		const ring = () => tile(page).evaluate((element) => getComputedStyle(element, "::after").animationName);
		expect(await ring()).toBe("none");
		await tile(page).hover();
		expect(await ring()).toBe("rainbow-rotate");

		// A keyboard reaches the tile itself, as it is the link
		await page.mouse.move(0, 0);
		expect(await ring()).toBe("none");
		await tile(page).focus();
		expect(await ring()).toBe("rainbow-rotate");

		await page.emulateMedia({ reducedMotion: "reduce" });
		expect(await ring()).toBe("none");
		expect((await look(card(page, "Survival"))).before).toContain("conic-gradient");
		expect(await page.evaluate(INFINITE)).toBe(0);
	});

	for (const [screen, viewport, item, gradient] of [
		["wide", { width: 1280, height: 800 }, "tbody tr", "linear-gradient(90deg, rgb(255, 0, 0)"],
		["narrow", { width: 375, height: 800 }, "main li", "conic-gradient(from Xdeg, rgb(255, 0, 0)"],
	] as const) {
		test(`a used profile and a running server stand out in their lists on a ${screen} screen`, async ({ page }) => {
			await page.setViewportSize(viewport);
			const world = new World(page);
			world.servers.push(world.makeServer("Broken", "crashed", CRASHED));
			const profile = (id: string, name: string, serverCount: number) => ({
				id,
				name,
				server_count: serverCount,
				game_id: IDS.game,
				kind: "shared",
				review_required: false,
				updated_at: "2026-01-01T00:00:00.000Z",
			});
			const items = [profile("p1", "Busy", 2), profile("p2", "Idle", 0)];
			world.route("GET", /^\/profiles$/, () => ({ json: { items, page: 1, per_page: 50, total: 2, next_cursor: null } }));
			await applyTheme(page, world, "dark");
			await world.install();

			for (const [path, used, unused] of [
				["/profiles", "Busy", "Idle"],
				["/servers", "Survival", "Broken"],
			] as const) {
				await page.goto(path);
				const entry = (name: string) => page.locator(item).filter({ has: page.getByRole("link", { name, exact: true }) });
				const ring = (name: string) =>
					entry(name).evaluate((element) => {
						const target = element.matches("tr") ? (element.querySelector("td") as Element) : element;
						const style = getComputedStyle(target, "::before");
						const title = element.querySelector("a")?.closest("span");
						return {
							ring: style.content === "none" ? "none" : style.backgroundImage.replace(/from [\d.]+deg/, "from Xdeg"),
							text: title ? getComputedStyle(title).webkitTextFillColor : "",
						};
					});
				await expect(entry(used)).toBeVisible();
				const off = { used: await ring(used), unused: await ring(unused) };
				expect(off.used.ring).toBe("none");

				await flip(page);
				const on = await ring(used);
				expect(on.ring).toContain(gradient);
				expect(on.text).toBe("rgba(0, 0, 0, 0)");
				expect(await ring(unused)).toEqual(off.unused);

				await flip(page);
				expect({ used: await ring(used), unused: await ring(unused) }).toEqual(off);
			}
		});
	}

	test("rows of running servers move only while in view, and not with reduced motion or forced colors", async ({ page }) => {
		await page.emulateMedia({ reducedMotion: "no-preference" });
		const world = new World(page);
		world.servers = Array.from({ length: 60 }, (_, index) => world.makeServer(`Server ${index}`, "running", `s${index}`));
		await applyTheme(page, world, "dark", { gamer: true });
		await world.install();
		await page.goto("/servers");
		const row = (name: string) => page.getByRole("row").filter({ has: page.getByRole("link", { name, exact: true }) });
		const motion = (name: string) =>
			row(name)
				.getByRole("cell")
				.first()
				.evaluate((cell) => getComputedStyle(cell, "::before").animationName);
		await expect.poll(() => motion("Server 0")).toBe("rainbow-slide");
		expect(await motion("Server 59")).toBe("none");
		await row("Server 59").scrollIntoViewIfNeeded();
		await expect.poll(() => motion("Server 59")).toBe("rainbow-slide");

		await page.emulateMedia({ reducedMotion: "reduce" });
		expect(await motion("Server 59")).toBe("none");
		await page.emulateMedia({ reducedMotion: "no-preference", forcedColors: "active" });
		await expect(row("Server 59").getByRole("cell").first()).toHaveCSS("position", "static");
		await expect(row("Server 59").locator("span.rainbow-text")).toHaveCSS("background-image", "none");
	});

	test("forced colors leave no transparent text", async ({ page }) => {
		await page.emulateMedia({ forcedColors: "active" });
		await dashboard(page);
		await flip(page);
		await expect(heading(page).locator("span")).not.toHaveCSS("-webkit-text-fill-color", "rgba(0, 0, 0, 0)");
		await expect(heading(page).locator("span")).toHaveCSS("background-image", "none");
	});

	for (const theme of ["dark", "darker", "hackerman", "bright", "light-custom"] as const) {
		test(`rainbow text stays readable in the ${theme} theme`, async ({ page }) => {
			await dashboard(page, theme);
			await flip(page);
			await page.getByRole("button", { name: /Account and settings for/ }).click();
			// The open panel hides the page from role queries
			const texts = [
				page.locator("main h2 span", { hasText: "Your servers" }),
				page.locator("main h3 span", { hasText: "Survival" }).first(),
				page.locator("label", { hasText: "Gamer Mode" }),
			];
			for (const text of texts) {
				const ratio = await text.evaluate((element) => {
					const context = document.createElement("canvas").getContext("2d", { willReadFrequently: true }) as CanvasRenderingContext2D;
					const luminance = (color: string): number => {
						context.fillStyle = color;
						context.fillRect(0, 0, 1, 1);
						const [r, g, b] = [...context.getImageData(0, 0, 1, 1).data].slice(0, 3).map((value) => {
							const channel = value / 255;
							return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
						});
						return 0.2126 * (r ?? 0) + 0.7152 * (g ?? 0) + 0.0722 * (b ?? 0);
					};
					let surface: Element | null = element;
					while (surface && getComputedStyle(surface).backgroundColor === "rgba(0, 0, 0, 0)") {
						surface = surface.parentElement;
					}
					const back = luminance(getComputedStyle(surface as Element).backgroundColor);
					const stops = getComputedStyle(element).backgroundImage.match(/(?:oklab|oklch|color|rgba?)\([^()]*\)/g) ?? [];
					return Math.min(
						...stops.map((stop) => {
							const front = luminance(stop);
							return (Math.max(front, back) + 0.05) / (Math.min(front, back) + 0.05);
						}),
					);
				});
				expect(ratio).toBeGreaterThanOrEqual(4.5);
			}
		});
	}
});

test.describe("style preview", () => {
	test("animates the background and effects with full motion", async ({ page }) => {
		await page.emulateMedia({ reducedMotion: "no-preference" });
		await page.goto("/__style");
		await expect(page.getByRole("heading", { name: "Style preview" })).toBeVisible();
		expect(await page.evaluate(INFINITE)).toBeGreaterThan(0);
	});

	test("runs no infinite animation under OS reduced motion", async ({ page }) => {
		await page.emulateMedia({ reducedMotion: "reduce" });
		await page.goto("/__style");
		await expect(page.getByRole("heading", { name: "Style preview" })).toBeVisible();
		expect(await page.evaluate(INFINITE)).toBe(0);
	});

	test("runs no infinite animation when the in-app toggle is reduced", async ({ page }) => {
		await page.emulateMedia({ reducedMotion: "no-preference" });
		await page.goto("/__style");
		await page.getByRole("button", { name: "Motion: reduced" }).click();
		expect(await page.evaluate(INFINITE)).toBe(0);
	});

	test("reports no CSP violations and no inline style attributes", async ({ page }) => {
		const violations: string[] = [];
		await page.addInitScript(() => {
			document.addEventListener("securitypolicyviolation", (event) => {
				(window as unknown as { __csp: string[] }).__csp = [...((window as unknown as { __csp?: string[] }).__csp ?? []), event.violatedDirective];
			});
		});
		await page.goto("/__style");
		await expect(page.getByRole("heading", { name: "Style preview" })).toBeVisible();
		await page.getByRole("button", { name: "Gamer mode" }).click();
		violations.push(...((await page.evaluate(() => (window as unknown as { __csp?: string[] }).__csp)) ?? []));
		expect(violations).toEqual([]);
		expect(await page.locator("[style]").count()).toBe(0);
	});
});
