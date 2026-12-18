import { expect, test } from "@playwright/test";

test.describe("list pages", () => {
	test("typing a search updates the URL and a reload keeps the results", async ({ page }) => {
		await page.goto("/__list");
		await expect(page.getByRole("heading", { name: "List preview", level: 1 })).toBeVisible();
		await page.getByRole("searchbox", { name: "Search" }).fill("conan");
		await expect(page).toHaveURL(/q=conan/);
		await expect(page.getByRole("row", { name: /Valheim/ })).toHaveCount(0);
		await page.reload();
		await expect(page.getByRole("searchbox", { name: "Search" })).toHaveValue("conan");
		await expect(page.getByRole("row", { name: /Conan Exiles profile/ }).first()).toBeVisible();
		await expect(page.getByRole("row", { name: /Valheim/ })).toHaveCount(0);
	});

	test("the back button restores the previous filter", async ({ page }) => {
		await page.goto("/__list");
		await page.getByRole("button", { name: "Valheim" }).click();
		await expect(page).toHaveURL(/game=Valheim/);
		await page.getByRole("button", { name: "Minecraft" }).click();
		await expect(page).toHaveURL(/game=Minecraft/);
		await page.goBack();
		await expect(page).toHaveURL(/game=Valheim/);
		await expect(page.getByRole("button", { name: "Valheim" })).toHaveAttribute("aria-pressed", "true");
		await expect(page.getByRole("row", { name: /Minecraft/ })).toHaveCount(0);
	});

	test("an invalid page opens page 1 and no results offers Clear filters", async ({ page }) => {
		await page.goto("/__list?page=abc");
		await expect(page.getByText("1-45 of 45").or(page.getByText(/^1-\d+ of 45$/))).toBeVisible();
		await page.getByRole("searchbox", { name: "Search" }).fill("zzz");
		await expect(page.getByRole("heading", { name: "No results" })).toBeVisible();
		await page.getByRole("button", { name: "Clear filters" }).click();
		await expect(page).not.toHaveURL(/q=/);
		await expect(page.getByRole("searchbox", { name: "Search" })).toHaveValue("");
		await expect(page.getByRole("table")).toBeVisible();
	});

	test("sorting sets aria-sort and uses no inline styles", async ({ page }) => {
		await page.goto("/__list");
		await page.getByRole("button", { name: "Players" }).click();
		await expect(page).toHaveURL(/sort=players/);
		await expect(page.getByRole("columnheader", { name: /Players/ })).toHaveAttribute("aria-sort", "ascending");
		expect(await page.locator("[style]").count()).toBe(0);
	});

	test("switches to cards under 768px", async ({ page }) => {
		await page.setViewportSize({ width: 375, height: 800 });
		await page.goto("/__list");
		await expect(page.getByRole("list", { name: "Profiles" })).toBeVisible();
		await expect(page.getByRole("table")).toHaveCount(0);
	});
});
