import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { ThemeFile } from "@/features/account/themeFile";
import { type CustomThemeColors, CustomThemeStyle, THEME_IDS } from "./themes";

const themesCss = readFileSync(resolve(process.cwd(), "src/styles/themes.css"), "utf8");
const tokensCss = readFileSync(resolve(process.cwd(), "src/styles/tokens.css"), "utf8");

function themeBlock(id: string): Map<string, string> {
	const match = new RegExp(`\\[data-theme="${id}"\\]\\s*\\{([^}]*)\\}`).exec(themesCss);
	const entries = new Map<string, string>();
	for (const line of (match?.[1] ?? "").split(";")) {
		const [name, value] = line.split(/:(.+)/s).map((part) => part?.trim() ?? "");
		if (name?.startsWith("--mud-palette-") && value) {
			entries.set(name.slice("--mud-palette-".length), value);
		}
	}
	return entries;
}

function channels(hex: string): number[] {
	return [1, 3, 5].map((offset) => Number.parseInt(hex.slice(offset, offset + 2), 16));
}

function luminance(hex: string): number {
	const [r = 0, g = 0, b = 0] = channels(hex).map((value) => {
		const c = value / 255;
		return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
	});
	return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(a: string, b: string): number {
	const [hi = 0, lo = 0] = [luminance(a), luminance(b)].sort((x, y) => y - x);
	return (hi + 0.05) / (lo + 0.05);
}

/** The surface tokens of a built-in theme: the defaults of `tokens.css` with the theme's own values on top. */
function themeValues(id: string): (name: string) => string {
	const block = new RegExp(`\\[data-theme="${id}"\\]\\s*\\{([^}]*)\\}`).exec(themesCss)?.[1] ?? "";
	const values = new Map<string, string>();
	for (const source of [tokensCss, block]) {
		for (const [, name = "", value = ""] of source.matchAll(/(--gw-[\w-]+): (#[0-9a-f]{6});/g)) {
			values.set(name, value);
		}
	}
	const palette = themeBlock(id);
	return (name) => (name.startsWith("--gw-") ? values.get(name) : palette.get(name.slice("--mud-palette-".length))) ?? "";
}

/** Text, muted text and links need 4.5:1 and control borders 3:1 on every surface. */
function expectReadable(get: (name: string) => string, label: string): void {
	const surfaces = [
		"--mud-palette-background",
		"--mud-palette-surface",
		"--gw-surface-2",
		"--gw-surface-overlay",
		"--gw-surface-sunken",
		"--gw-surface-code",
	];
	const link = get("--gw-link");
	const foregrounds: readonly [string, string, number][] = [
		["text", get("--mud-palette-text-primary"), 4.5],
		["muted text", get("--mud-palette-text-secondary"), 4.5],
		["link", link.startsWith("#") ? link : get("--mud-palette-primary"), 4.5],
		["control border", get("--mud-palette-lines-inputs"), 3],
	];
	for (const surface of surfaces) {
		const background = get(surface);
		expect(background, `${label} ${surface}`).toMatch(/^#[0-9a-f]{6}$/);
		for (const [role, color, minimum] of foregrounds) {
			expect(contrast(color, background), `${label} ${role} ${color} on ${surface} ${background}`).toBeGreaterThanOrEqual(minimum);
		}
	}
}

/** Flattens an rgba text colour over an opaque background. */
function flatten(value: string, background: string): string {
	const match = /rgba\((\d+), (\d+), (\d+), ([\d.]+)\)/.exec(value);
	if (!match) {
		return value;
	}
	const alpha = Number(match[4]);
	const backdrop = channels(background);
	const mixed = [1, 2, 3].map((i, index) => Math.round(Number(match[i]) * alpha + (backdrop[index] ?? 0) * (1 - alpha)));
	return `#${mixed.map((v) => v.toString(16).padStart(2, "0")).join("")}`;
}

describe("theme stylesheet", () => {
	it("defines every theme with its accent rgb triplets", () => {
		for (const id of THEME_IDS) {
			const block = themeBlock(id);
			for (const accent of ["primary", "secondary", "tertiary", "info", "success", "warning", "error"]) {
				const hex = block.get(accent) ?? "";
				expect(hex, `${id} ${accent}`).toMatch(/^#[0-9a-f]{6}$/);
				expect(block.get(`${accent}-rgb`)).toBe(channels(hex).join(", "));
			}
		}
	});

	it.each(["dark", "hackerman"])("keeps the %s theme text at WCAG AA contrast", (id) => {
		const block = themeBlock(id);
		const get = (name: string) => block.get(name) ?? "";
		for (const base of [get("surface"), get("background")]) {
			for (const textVar of ["text-primary", "text-secondary"]) {
				expect(contrast(flatten(get(textVar), base), base), `${textVar} on ${base}`).toBeGreaterThanOrEqual(4.5);
			}
		}
		expect(contrast(flatten(get("appbar-text"), get("appbar-background")), get("appbar-background"))).toBeGreaterThanOrEqual(4.5);
		expect(contrast(flatten(get("drawer-text"), get("drawer-background")), get("drawer-background"))).toBeGreaterThanOrEqual(4.5);
	});

	it.each(THEME_IDS)("keeps %s readable on every surface", (id) => {
		expectReadable(themeValues(id), id);
	});

	it("draws the Hackerman success colour in green", () => {
		const [r = 0, g = 0, b = 0] = channels(themeBlock("hackerman").get("success") ?? "#000000");
		expect(g).toBeGreaterThan(r * 2);
		expect(g).toBeGreaterThan(b * 2);
	});

	it("keeps the Bright theme text at WCAG AA contrast", () => {
		const block = themeBlock("bright");
		const get = (name: string) => block.get(name) ?? "";
		const surface = get("surface");
		const background = get("background");
		for (const base of [surface, background]) {
			for (const textVar of ["text-primary", "text-secondary"]) {
				expect(contrast(flatten(get(textVar), base), base), `${textVar} on ${base}`).toBeGreaterThanOrEqual(4.5);
			}
			for (const accent of ["primary", "secondary", "tertiary", "info", "success", "warning", "error"]) {
				expect(contrast(get(accent), base), `${accent} on ${base}`).toBeGreaterThanOrEqual(4.5);
			}
		}
		expect(contrast(get("appbar-text"), get("appbar-background"))).toBeGreaterThanOrEqual(4.5);
		expect(contrast(flatten(get("drawer-text"), get("drawer-background")), get("drawer-background"))).toBeGreaterThanOrEqual(4.5);
	});
});

describe("CustomThemeStyle", () => {
	const valid = {
		primary: "#C9E302",
		secondary: "#EB7003",
		tertiary: "#BCB9B6",
		surface: "#222222",
		background: "#000000",
		titleBar: "#1f1f1f",
		navBar: "#2f2f2f",
		success: "#007E33",
		info: "#2196f3",
		warning: "#ff9800",
		error: "#df0808",
	};

	it("accepts only #RRGGBB values", () => {
		expect(CustomThemeStyle.isHexColor("#a1B2c3")).toBe(true);
		for (const bad of ["red", "#fff", "#12345g", "#1234567", "url(x)", "#000000;color:red", "", 5, null]) {
			expect(CustomThemeStyle.isHexColor(bad)).toBe(false);
		}
	});

	it("rejects a colour set containing any invalid field", () => {
		expect(CustomThemeStyle.parse(valid)).not.toBeNull();
		expect(CustomThemeStyle.parse({ ...valid, error: "red; background: url(//x)" })).toBeNull();
		expect(CustomThemeStyle.parse({ ...valid, info: undefined })).toBeNull();
		expect(CustomThemeStyle.parse(null)).toBeNull();
	});

	it("writes and clears palette properties", () => {
		const root = document.createElement("div");
		const colors = CustomThemeStyle.parse(valid);
		expect(colors).not.toBeNull();
		if (!colors) {
			return;
		}
		const style = new CustomThemeStyle(root);
		style.apply(colors);
		expect(root.style.getPropertyValue("--mud-palette-primary")).toBe("#c9e302");
		expect(root.style.getPropertyValue("--mud-palette-primary-rgb")).toBe("201, 227, 2");
		expect(root.style.getPropertyValue("--mud-palette-appbar-background")).toBe("#1f1f1f");
		style.clear();
		expect(root.getAttribute("style") ?? "").toBe("");
	});
});

describe("derived custom theme", () => {
	const light: CustomThemeColors = {
		primary: "#1565ae",
		secondary: "#ce3468",
		tertiary: "#137f68",
		surface: "#ffffff",
		background: "#f4f5f7",
		titleBar: "#1a75c5",
		navBar: "#ffffff",
		success: "#007430",
		info: "#1d66b0",
		warning: "#8a5a00",
		error: "#b8303f",
	};
	const dark: CustomThemeColors = { ...light, primary: "#7e6fff", surface: "#1e1e2d", background: "#1a1a27", titleBar: "#1a1a27", navBar: "#1a1a27" };
	const lowContrast: CustomThemeColors = {
		...light,
		primary: "#888888",
		secondary: "#808080",
		surface: "#7f7f7f",
		background: "#777777",
		titleBar: "#777777",
		navBar: "#808080",
	};

	function applied(colors: CustomThemeColors): (name: string) => string {
		const root = document.createElement("div");
		new CustomThemeStyle(root).apply(colors);
		return (name) => root.style.getPropertyValue(name);
	}

	it.each([
		["light", light, "light"],
		["dark", dark, "dark"],
		["low-contrast", lowContrast, "light"],
	])("keeps a %s theme readable on every surface", (label, colors, scheme) => {
		const get = applied(colors);
		expect(get("color-scheme")).toBe(scheme);
		expectReadable(get, label);
		for (const [text, bar] of [
			["--mud-palette-appbar-text", colors.titleBar],
			["--mud-palette-drawer-text", colors.navBar],
		] as const) {
			expect(contrast(get(text), bar), `${label} ${text}`).toBeGreaterThanOrEqual(4.5);
		}
	});

	it("keeps readable accent colours as text and replaces unreadable ones", () => {
		expect(applied(light)("--mud-palette-text-primary")).toBe("#1565ae");
		expect(applied(dark)("--mud-palette-text-primary")).toBe("#ffffff");
		expect(applied(dark)("--mud-palette-primary")).toBe("#7e6fff");
	});

	it("keeps text readable on the surfaces when the page background has the opposite scheme", () => {
		const get = applied({ ...light, background: "#000000" });
		expect(get("color-scheme")).toBe("light");
		for (const surface of ["--mud-palette-surface", "--gw-surface-2", "--gw-surface-overlay", "--gw-surface-sunken"]) {
			expect(contrast(get("--mud-palette-text-primary"), get(surface)), surface).toBeGreaterThanOrEqual(4.5);
		}
	});

	it("loads a saved theme without changing its colours", () => {
		const stored = {
			name: "Saved",
			primary: "#c9e302",
			secondary: "#eb7003",
			tertiary: "#bcb9b6",
			surface: "#222222",
			background: "#000000",
			title_bar: "#1f1f1f",
			nav_bar: "#2f2f2f",
			success: "#007e33",
			error: "#df0808",
			info: "#2196f3",
			warning: "#ff9800",
		};
		const theme = ThemeFile.clean(stored);
		expect(theme).toEqual(stored);
		if (!theme) {
			return;
		}
		const get = applied(ThemeFile.toColors(theme));
		for (const name of ["primary", "secondary", "tertiary", "surface", "background", "success", "info", "warning", "error"] as const) {
			expect(get(`--mud-palette-${name}`), name).toBe(stored[name]);
		}
		expect(get("--mud-palette-appbar-background")).toBe(stored.title_bar);
		expect(get("--mud-palette-drawer-background")).toBe(stored.nav_bar);
	});
});
