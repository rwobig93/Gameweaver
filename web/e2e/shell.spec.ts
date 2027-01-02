import { expect, type Locator, type Page, test } from "@playwright/test";

const SESSION = {
	banners: { top: null, bottom: null },
	csrf: { header: "x-gw-csrf", value: "1" },
	insecure_cookie: false,
	permissions: { admin: true, roles: [{ id: "r1", name: "Admin" }], verbs: [] },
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

async function signedIn(page: Page, signedInNow = true): Promise<void> {
	await page.route("**/api/v1/session", (route) =>
		signedInNow ? route.fulfill({ json: SESSION }) : route.fulfill({ status: 401, json: { code: "unauthorized", message: "Sign in", request_id: "r1" } }),
	);
}

test.describe("app shell", () => {
	test("the skip link is the first tab stop", async ({ page }) => {
		await signedIn(page);
		await page.goto("/");
		await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
		await page.keyboard.press("Tab");
		await expect(page.getByRole("link", { name: "Skip to main content" })).toBeFocused();
		await page.keyboard.press("Enter");
		await expect(page.locator("#main-content")).toBeFocused();
	});

	test("navigation updates the title and focuses the heading", async ({ page }) => {
		await signedIn(page);
		await page.goto("/");
		await expect(page).toHaveTitle("Dashboard - Gameweaver");
		await page.route("**/api/v1/notifications?**", (route) => route.fulfill({ json: { items: [], next_before: null, unread: 0 } }));
		await page.getByRole("button", { name: "Notifications", exact: true }).click();
		await expect(page.getByRole("heading", { name: "Notifications", level: 1 })).toBeFocused();
		await expect(page).toHaveTitle("Notifications - Gameweaver");
	});

	test("the mini navigation keeps its expanded state across reloads", async ({ page }) => {
		await signedIn(page);
		await page.setViewportSize({ width: 1280, height: 800 });
		await page.goto("/");
		await page.getByRole("button", { name: "Expand navigation" }).click();
		await page.reload();
		await expect(page.getByRole("button", { name: "Collapse navigation" })).toHaveAttribute("aria-expanded", "true");
		expect(await page.locator("nav[aria-label='Main']").evaluate((element) => element.getBoundingClientRect().width)).toBeGreaterThan(150);
	});

	test("the navigation rail stays in view while the page scrolls and scrolls itself on a short window", async ({ page }) => {
		await signedIn(page);
		await page.setViewportSize({ width: 1280, height: 300 });
		await page.goto("/");
		const rail = page.getByRole("navigation", { name: "Main" });
		await expect(rail).toBeVisible();
		// Taller than the window, whatever the page holds
		await page.locator("#main-content").evaluate((main) => {
			(main as HTMLElement).style.minHeight = "2000px";
		});
		await page.mouse.wheel(0, 1500);
		await expect.poll(() => page.evaluate(() => window.scrollY)).toBeGreaterThan(1000);
		const box = await rail.boundingBox();
		expect(box?.y).toBe(48);
		expect(box?.height).toBe(252);
		const last = rail.getByRole("link").last();
		await last.focus();
		await expect(last).toBeInViewport({ ratio: 1 });
		expect(await rail.evaluate((element) => element.scrollTop)).toBeGreaterThan(0);
	});

	test("the overlay navigation opens and closes with the keyboard at 375px", async ({ page }) => {
		await signedIn(page);
		await page.setViewportSize({ width: 375, height: 700 });
		await page.goto("/");
		const opener = page.getByRole("button", { name: "Open navigation" });
		await opener.focus();
		await page.keyboard.press("Enter");
		const drawer = page.getByRole("dialog", { name: "Navigation" });
		await expect(drawer).toBeVisible();
		await expect(drawer.getByRole("link", { name: "Dashboard" })).toBeVisible();
		await page.keyboard.press("Escape");
		await expect(drawer).toBeHidden();
		await expect(opener).toBeFocused();
		await expect(page.getByRole("navigation", { name: "Primary" })).toBeVisible();
	});

	test.describe("sliding panels", () => {
		// Hidden elements count: the page stays hidden from assistive technology until a closing panel is gone
		const avatar = (page: Page) => page.getByRole("button", { name: /Account and settings for/, includeHidden: true });
		const settings = (page: Page) => page.getByRole("dialog", { name: "Settings" });

		/** Holds every panel animation on its current frame until the returned function runs, so a closing panel can be inspected. */
		async function holdAnimations(page: Page): Promise<() => Promise<void>> {
			const style = await page.addStyleTag({ content: "[data-state] { animation-play-state: paused !important; }" });
			return () => style.evaluate((element) => (element as Element).remove());
		}

		const animationOf = (panel: Locator) =>
			panel.evaluate((element) => {
				const style = getComputedStyle(element);
				return { name: style.animationName, duration: style.animationDuration };
			});

		const settled = (panel: Locator) => panel.evaluate(async (element) => void (await Promise.all(element.getAnimations().map((a) => a.finished))));

		const sidewaysOverflow = (page: Page) => page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
		/** The right edge the panel is anchored to: that of the overlay behind it, which leaves out a reserved scrollbar gutter. */
		const anchorEdge = (page: Page) =>
			page.evaluate(() => document.querySelector("body > div[data-state]:not([role])")?.getBoundingClientRect().right ?? 0);

		async function openSettings(page: Page): Promise<Locator> {
			await signedIn(page);
			await page.goto("/");
			await avatar(page).click();
			const panel = settings(page);
			await settled(panel);
			return panel;
		}

		test("the avatar slides the settings panel in from the right", async ({ page }) => {
			await signedIn(page);
			await page.goto("/");
			await expect(avatar(page)).toBeVisible();
			const release = await holdAnimations(page);
			await avatar(page).click();
			const panel = settings(page);
			expect(await animationOf(panel)).toEqual({ name: expect.stringContaining("slide-in"), duration: "0.225s" });
			expect((await panel.boundingBox())?.x).toBeGreaterThanOrEqual(await anchorEdge(page));
			expect(await sidewaysOverflow(page)).toBeLessThanOrEqual(0);
			await release();
			await settled(panel);
			const box = await panel.boundingBox();
			expect((box?.x ?? 0) + (box?.width ?? 0)).toBe(await anchorEdge(page));
		});

		const closers: [string, (page: Page) => Promise<void>][] = [
			["the close button", (page) => page.getByRole("button", { name: "Close settings" }).click()],
			["Escape", (page) => page.keyboard.press("Escape")],
			["a click outside", (page) => page.mouse.click(20, 300)],
		];
		for (const [how, close] of closers) {
			test(`${how} slides the settings panel out, then removes it and returns focus`, async ({ page }) => {
				const panel = await openSettings(page);
				const release = await holdAnimations(page);
				await close(page);
				await expect(page.locator("[role=dialog]")).toHaveAttribute("data-state", "closed");
				expect(await animationOf(page.locator("[role=dialog]"))).toEqual({ name: expect.stringContaining("slide-out"), duration: "0.225s" });
				await expect(panel).toHaveCSS("pointer-events", "none");
				await expect(page.locator("body")).not.toHaveCSS("pointer-events", "none");
				expect(await sidewaysOverflow(page)).toBeLessThanOrEqual(0);
				await release();
				await expect(page.locator("[role=dialog]")).toHaveCount(0);
				await expect(avatar(page)).toBeFocused();
			});
		}

		test("the settings panel opens again while it is still closing", async ({ page }) => {
			const panel = await openSettings(page);
			const release = await holdAnimations(page);
			await page.keyboard.press("Escape");
			await expect(page.locator("[role=dialog]")).toHaveAttribute("data-state", "closed");
			await avatar(page).click();
			await release();
			await expect(panel).toHaveAttribute("data-state", "open");
			await settled(panel);
			await expect(panel).toBeVisible();
			expect(await panel.evaluate((element) => element.contains(document.activeElement))).toBe(true);
			await page.keyboard.press("Escape");
			await expect(page.locator("[role=dialog]")).toHaveCount(0);
			await expect(avatar(page)).toBeFocused();
		});

		for (const motion of ["the system setting", "the switch in the panel"]) {
			test(`reduced motion from ${motion} opens and closes the panel at once`, async ({ page }) => {
				if (motion === "the system setting") {
					await page.emulateMedia({ reducedMotion: "reduce" });
				}
				const panel = await openSettings(page);
				if (motion === "the switch in the panel") {
					await panel.getByRole("combobox", { name: "Motion" }).click();
					await page.getByRole("option", { name: "Reduced" }).click();
				}
				expect((await animationOf(panel)).name).toBe("none");
				await holdAnimations(page);
				await page.keyboard.press("Escape");
				await expect(page.locator("[role=dialog]")).toHaveCount(0);
				await expect(avatar(page)).toBeFocused();
			});
		}

		test("the narrow screen navigation slides in from the left and leaves focus on the next page", async ({ page }) => {
			await signedIn(page);
			await page.setViewportSize({ width: 375, height: 700 });
			await page.goto("/");
			const opener = page.getByRole("button", { name: "Open navigation" });
			await expect(opener).toBeVisible();
			const release = await holdAnimations(page);
			await opener.click();
			const drawer = page.getByRole("dialog", { name: "Navigation" });
			expect((await animationOf(drawer)).name).toContain("slide-in");
			const start = await drawer.boundingBox();
			expect((start?.x ?? 0) + (start?.width ?? 0)).toBeLessThanOrEqual(0);
			expect(await sidewaysOverflow(page)).toBeLessThanOrEqual(0);
			await release();
			await settled(drawer);
			expect((await drawer.boundingBox())?.x).toBe(0);
			await drawer.getByRole("link", { name: "Servers" }).click();
			await expect(page.locator("[role=dialog]")).toHaveCount(0);
			await expect(page.getByRole("heading", { level: 1 })).toBeFocused();
		});
	});

	test.describe("navigation rail animation", () => {
		const rail = (page: Page) => page.getByRole("navigation", { name: "Main" });
		const toggle = (page: Page) => page.getByRole("button", { name: /^(Expand|Collapse) navigation$/ });
		const width = async (page: Page) => (await rail(page).boundingBox())?.width;
		const icons = (page: Page) =>
			rail(page)
				.locator("svg")
				.evaluateAll((list) => list.map((icon) => `${icon.getBoundingClientRect().x},${icon.getBoundingClientRect().y}`));
		const transitions = (page: Page) => page.evaluate(() => document.getAnimations().filter((a) => a instanceof CSSTransition).length);

		/**
		 * Clicks the toggle and stops the rail's transitions halfway, so the moving rail can be inspected. The page itself
		 * stops them as they start: one round trip from here can outlast all 225 ms.
		 */
		const toggleAndHoldHalfway = async (page: Page) => {
			await rail(page).evaluate((element) => {
				element.removeAttribute("data-held");
				const hold = (event: Event) => {
					if (event.target !== element || (event as TransitionEvent).propertyName !== "width") {
						return;
					}
					element.removeEventListener("transitionrun", hold);
					// The labels hide by a transition of their own
					for (const transition of element.getAnimations({ subtree: true })) {
						transition.pause();
						transition.currentTime = 100;
					}
					element.setAttribute("data-held", "");
				};
				element.addEventListener("transitionrun", hold);
			});
			await toggle(page).click();
			await expect(rail(page), "the rail has no transition").toHaveAttribute("data-held");
		};
		const finish = (page: Page) =>
			page.evaluate(() => {
				for (const animation of document.getAnimations()) {
					if (animation instanceof CSSTransition) {
						animation.finish();
					}
				}
			});

		async function open(page: Page): Promise<void> {
			await signedIn(page);
			await page.setViewportSize({ width: 1280, height: 800 });
			await page.goto("/");
			await expect(rail(page)).toBeVisible();
		}

		test("the rail grows and shrinks over 225 ms, uncovering labels beside icons that stay put", async ({ page }) => {
			await open(page);
			await expect(rail(page)).toHaveCSS("transition", "width 0.225s cubic-bezier(0, 0, 0.2, 1)");
			const before = await icons(page);
			const main = page.locator("#main-content");
			const start = (await main.boundingBox())?.x ?? 0;
			const label = rail(page).getByText("Dashboard", { exact: true });
			await expect(label).toBeHidden();

			await toggleAndHoldHalfway(page);
			const halfway = (await width(page)) ?? 0;
			expect(halfway).toBeGreaterThan(58);
			expect(halfway).toBeLessThan(220);
			await expect(label).toBeVisible();
			expect((await label.boundingBox())?.height).toBeLessThan(30);
			expect(await icons(page)).toEqual(before);
			expect(await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)).toBeLessThanOrEqual(0);
			await finish(page);
			await expect.poll(() => width(page)).toBe(220);
			expect(await icons(page)).toEqual(before);
			await expect(toggle(page)).toBeFocused();
			await expect(rail(page).getByRole("link", { name: "Dashboard" })).toBeVisible();

			await toggleAndHoldHalfway(page);
			await expect(label).toBeVisible();
			expect(await icons(page)).toEqual(before);
			await finish(page);
			await expect(label).toBeHidden();
			expect(await width(page)).toBe(58);
			expect((await main.boundingBox())?.x).toBe(start);
			await expect(rail(page).getByRole("link", { name: "Dashboard" })).toBeVisible();
			await rail(page).getByRole("link", { name: "Servers" }).focus();
			await expect(page.getByRole("tooltip")).toHaveText("Servers");
		});

		test("nothing moves on the first load, on a page change or across the narrow width", async ({ page }) => {
			await open(page);
			await toggle(page).click();
			await finish(page);
			await page.addInitScript(() => {
				document.addEventListener("transitionrun", (event) => {
					if (event.propertyName === "width" || event.propertyName === "visibility") {
						document.documentElement.dataset.moved = "yes";
					}
				});
			});
			await page.reload();
			await expect(toggle(page)).toHaveAttribute("aria-expanded", "true");
			expect(await width(page)).toBe(220);
			await rail(page).getByRole("link", { name: "Servers" }).click();
			await expect(page.getByRole("heading", { name: "Servers", level: 1 })).toBeVisible();
			await page.setViewportSize({ width: 375, height: 700 });
			await expect(rail(page)).toHaveCount(0);
			await page.setViewportSize({ width: 1280, height: 800 });
			await expect(rail(page)).toBeVisible();
			expect(await width(page)).toBe(220);
			await expect(page.locator("html")).not.toHaveAttribute("data-moved", "yes");
		});

		for (const source of ["the system", "the app"]) {
			test(`reduced motion from ${source} moves the rail at once`, async ({ page }) => {
				if (source === "the system") {
					await page.emulateMedia({ reducedMotion: "reduce" });
				} else {
					await page.addInitScript(() => window.localStorage.setItem("gw.motion", "reduced"));
				}
				await open(page);
				// A transition could be over before the count below, so its absence shows in the style first
				await expect(rail(page)).toHaveCSS("transition-duration", "0s");
				await toggle(page).click();
				expect(await transitions(page)).toBe(0);
				expect(await width(page)).toBe(220);
			});
		}

		test("full motion chosen in the app keeps the animation under OS reduced motion", async ({ page }) => {
			await page.emulateMedia({ reducedMotion: "reduce" });
			await page.addInitScript(() => window.localStorage.setItem("gw.motion", "full"));
			await open(page);
			await expect(rail(page)).toHaveCSS("transition-duration", "0.225s");
		});
	});

	test("has no horizontal scroll at 320px", async ({ page }) => {
		await signedIn(page);
		await page.setViewportSize({ width: 320, height: 640 });
		await page.goto("/");
		await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
		const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
		expect(overflow).toBeLessThanOrEqual(0);
	});

	test("an anonymous deep link goes to sign-in and returns afterward", async ({ page }) => {
		let authenticated = false;
		await page.route("**/api/v1/session", (route) =>
			authenticated
				? route.fulfill({ json: SESSION })
				: route.fulfill({ status: 401, json: { code: "unauthorized", message: "Sign in", request_id: "r1" } }),
		);
		await page.goto("/servers");
		await expect(page).toHaveURL(/\/login\?return_to=%2Fservers(%3F|$)/);
		await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
		authenticated = true;
		await page.goto(new URL(page.url()).searchParams.get("return_to") ?? "/");
		await expect(page).toHaveURL(/\/servers(\?|$)/);
		await expect(page.getByRole("navigation", { name: "Main" })).toBeVisible();
	});

	test("a missing route chunk reloads once and then shows an error", async ({ page }) => {
		await signedIn(page);
		let attempts = 0;
		await page.route(/tsr-split/, (route) => {
			attempts += 1;
			return route.abort();
		});
		await page.goto("/");
		await expect(page.getByRole("alert")).toContainText("could not be loaded");
		expect(attempts).toBeGreaterThan(0);
		const loads = attempts;
		await page.waitForTimeout(1500);
		expect(attempts).toBe(loads);
		expect(await page.evaluate(() => Object.keys(window.sessionStorage).filter((key) => key.startsWith("gw.chunk-reload.")).length)).toBe(1);
	});

	test("the style preview route exists in development", async ({ page }) => {
		await page.goto("/__style");
		await expect(page.getByRole("heading", { name: "Style preview" })).toBeVisible();
	});
});
