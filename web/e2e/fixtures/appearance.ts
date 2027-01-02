import type { Page } from "@playwright/test";
import type { World } from "./world";

/** A light palette for a custom theme, the case the built-in themes do not cover. */
const LIGHT_PALETTE = {
	name: "Light custom",
	primary: "#3f37c9",
	secondary: "#03dac6",
	tertiary: "#1ec8a5",
	surface: "#ffffff",
	background: "#eef1f6",
	title_bar: "#dfe6f5",
	nav_bar: "#f6f7fb",
	success: "#0bba83",
	error: "#f64e62",
	info: "#4a86ff",
	warning: "#ffa800",
};

export type ThemeChoice = "dark" | "darker" | "hackerman" | "bright" | "light-custom";

/** Puts a theme on the browser and the mocked account, so signed-in and public layouts agree. */
export async function applyTheme(page: Page, world: World, choice: ThemeChoice, { gamer = false }: { gamer?: boolean } = {}): Promise<void> {
	const custom = choice === "light-custom";
	const id = custom ? "custom-1" : choice;
	const { name: _, ...palette } = LIGHT_PALETTE;
	const colors = Object.fromEntries(Object.entries(palette).map(([key, value]) => [key.replace(/_(\w)/g, (_match, letter) => letter.toUpperCase()), value]));
	await page.addInitScript(
		([theme, cache]) => {
			window.localStorage.setItem("gw.theme", theme as string);
			if (cache) {
				window.localStorage.setItem("gw.custom-themes", JSON.stringify({ "custom-1": cache }));
			}
		},
		[id, custom ? colors : null] as const,
	);
	if (gamer) {
		await page.addInitScript(() => window.localStorage.setItem("gw.gamer", "on"));
	}
	world.route("GET", /^\/me\/preferences$/, () => ({
		json: {
			theme: id,
			gamer_mode: gamer,
			motion: "system",
			drawer_open: false,
			density: "comfortable",
			timezone: null,
			custom_themes: [custom ? LIGHT_PALETTE : null, null, null],
			avatar_etag: null,
		},
	}));
}

/** The light palette as a theme file, for the import preview. */
export function themeFile(name: string): string {
	return JSON.stringify({ kind: "gameweaver-theme", schema_version: 1, theme: { ...LIGHT_PALETTE, name } });
}
