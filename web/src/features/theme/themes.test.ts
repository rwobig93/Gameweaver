import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { CustomThemeStyle, THEME_IDS } from "./themes";

const themesCss = readFileSync(resolve(process.cwd(), "src/styles/themes.css"), "utf8");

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
		expect(root.style.getPropertyValue("--mud-palette-primary")).toBe("");
	});
});
