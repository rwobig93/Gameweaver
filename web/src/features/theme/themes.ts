export const THEME_IDS = ["dark", "darker", "hackerman", "bright", "custom-1", "custom-2", "custom-3"] as const;

export type ThemeId = (typeof THEME_IDS)[number];

export type CustomThemeId = Extract<ThemeId, `custom-${number}`>;

export type ColorScheme = "dark" | "light";

export type MotionPreference = "system" | "reduced" | "full";

export const MOTION_PREFERENCES: readonly MotionPreference[] = ["system", "reduced", "full"];

export interface ThemeDefinition {
	id: ThemeId;
	label: string;
	description: string;
	scheme: ColorScheme;
}

/** Theme catalog; the palette values live in `styles/themes.css`. */
export const THEMES: readonly ThemeDefinition[] = [
	{ id: "dark", label: "Dark", description: "Easy on the eyes and awesome, do not forget awesome", scheme: "dark" },
	{ id: "darker", label: "Darker", description: "For when dark is not dark enough", scheme: "dark" },
	{ id: "hackerman", label: "Hackerman", description: "Green on black, terminal style", scheme: "dark" },
	{ id: "bright", label: "Bright", description: "A real light theme", scheme: "light" },
	{ id: "custom-1", label: "Custom 1", description: "First custom theme", scheme: "dark" },
	{ id: "custom-2", label: "Custom 2", description: "Second custom theme", scheme: "dark" },
	{ id: "custom-3", label: "Custom 3", description: "Third custom theme", scheme: "dark" },
];

export const DEFAULT_DARK_THEME: ThemeId = "dark";
export const DEFAULT_LIGHT_THEME: ThemeId = "bright";

export function isThemeId(value: unknown): value is ThemeId {
	return typeof value === "string" && (THEME_IDS as readonly string[]).includes(value);
}

export function isMotionPreference(value: unknown): value is MotionPreference {
	return typeof value === "string" && (MOTION_PREFERENCES as readonly string[]).includes(value);
}

export function isCustomThemeId(id: ThemeId): id is CustomThemeId {
	return id.startsWith("custom-");
}

/** User-editable colors of a custom theme; every value is a `#RRGGBB` string. */
export interface CustomThemeColors {
	primary: string;
	secondary: string;
	tertiary: string;
	surface: string;
	background: string;
	titleBar: string;
	navBar: string;
	success: string;
	info: string;
	warning: string;
	error: string;
}

type CustomColorKey = keyof CustomThemeColors;

const CUSTOM_COLOR_KEYS: readonly CustomColorKey[] = [
	"primary",
	"secondary",
	"tertiary",
	"surface",
	"background",
	"titleBar",
	"navBar",
	"success",
	"info",
	"warning",
	"error",
];

const HEX_COLOR = /^#[0-9a-fA-F]{6}$/;

/** Accent colors that also need a `-rgb` triplet variable for `rgba(var(...), alpha)` usage. */
const ACCENT_KEYS = new Set<CustomColorKey>(["primary", "secondary", "tertiary", "info", "success", "warning", "error"]);

/** Palette variables each custom color drives directly; text and border colors are derived from them. */
const CUSTOM_COLOR_TARGETS: Record<CustomColorKey, readonly string[]> = {
	primary: ["primary"],
	secondary: ["secondary"],
	tertiary: ["tertiary"],
	surface: ["surface"],
	background: ["background"],
	titleBar: ["appbar-background"],
	navBar: ["background-gray", "drawer-background"],
	success: ["success"],
	info: ["info"],
	warning: ["warning"],
	error: ["error"],
};

const BLACK = "#000000";
const WHITE = "#ffffff";
const TEXT_CONTRAST = 4.5;
const CONTROL_CONTRAST = 3;

/** Values that depend only on whether the surface is light or dark. */
const SCHEME_PROPERTIES: Record<ColorScheme, Readonly<Record<string, string>>> = {
	dark: {
		"--gw-scrim": "rgb(0 0 0 / 0.6)",
		"--gw-elevation-raised": "0 1px 2px rgb(0 0 0 / 0.4)",
		"--gw-elevation-hover": "0 4px 12px rgb(0 0 0 / 0.45)",
		"--gw-elevation-overlay": "0 12px 32px rgb(0 0 0 / 0.55)",
		"--mud-palette-text-disabled": "rgba(255, 255, 255, 0.26)",
		"--mud-palette-action-default": "#adadb1",
		"--mud-palette-action-disabled": "rgba(255, 255, 255, 0.26)",
		"--mud-palette-action-disabled-background": "rgba(255, 255, 255, 0.12)",
		"--mud-palette-table-striped": "rgba(255, 255, 255, 0.2)",
		"--mud-palette-skeleton": "rgba(255, 255, 255, 0.11)",
	},
	light: {
		"--gw-scrim": "rgb(16 24 40 / 0.45)",
		"--gw-elevation-raised": "0 1px 2px rgb(16 24 40 / 0.06)",
		"--gw-elevation-hover": "0 4px 12px rgb(16 24 40 / 0.1)",
		"--gw-elevation-overlay": "0 12px 32px rgb(16 24 40 / 0.16)",
		"--mud-palette-text-disabled": "rgba(0, 0, 0, 0.38)",
		"--mud-palette-action-default": "rgba(0, 0, 0, 0.54)",
		"--mud-palette-action-disabled": "rgba(0, 0, 0, 0.26)",
		"--mud-palette-action-disabled-background": "rgba(0, 0, 0, 0.12)",
		"--mud-palette-table-striped": "rgba(0, 0, 0, 0.04)",
		"--mud-palette-skeleton": "rgba(0, 0, 0, 0.11)",
	},
};

function channels(hex: string): number[] {
	return [1, 3, 5].map((offset) => Number.parseInt(hex.slice(offset, offset + 2), 16));
}

function luminance(hex: string): number {
	const [r = 0, g = 0, b = 0] = channels(hex).map((value) => {
		const channel = value / 255;
		return channel <= 0.03928 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
	});
	return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(first: string, second: string): number {
	const [a, b] = [luminance(first), luminance(second)];
	return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
}

/** `share` of `over` painted on `base`. */
function mix(base: string, over: string, share: number): string {
	const top = channels(over);
	const mixed = channels(base).map((value, index) => Math.round(value + ((top[index] ?? 0) - value) * share));
	return `#${mixed.map((value) => value.toString(16).padStart(2, "0")).join("")}`;
}

function readableOn(color: string, backgrounds: readonly string[], minimum: number): boolean {
	return backgrounds.every((background) => contrast(color, background) >= minimum);
}

/** Black or white, whichever reads better on `background`. */
function inkFor(background: string): string {
	return contrast(BLACK, background) >= contrast(WHITE, background) ? BLACK : WHITE;
}

/** The weakest mix of `ink` into `base`, from `share` upward, that reaches `minimum` on every background; `ink` when none does. */
function inkMix(base: string, ink: string, share: number, backgrounds: readonly string[], minimum: number): string {
	for (let step = share; step < 1; step += 0.05) {
		const color = mix(base, ink, step);
		if (readableOn(color, backgrounds, minimum)) {
			return color;
		}
	}
	return ink;
}

/** The scheme of custom colors follows the surface, whatever the catalog says about the theme. */
function schemeOfSurface(surface: string): ColorScheme {
	return inkFor(surface) === BLACK ? "light" : "dark";
}

/** Surface, text, border and state values that keep a custom theme readable, whatever colors it holds. */
function derivedProperties(colors: CustomThemeColors): Record<string, string> {
	const ink = inkFor(colors.surface);
	const scheme = schemeOfSurface(colors.surface);
	const away = ink === BLACK ? WHITE : BLACK;
	// A surface tinted toward the ink, or away from it when the tint would cost the text its contrast
	const raise = (share: number): string => {
		const tinted = mix(colors.surface, ink, share);
		return contrast(ink, tinted) >= TEXT_CONTRAST ? tinted : mix(colors.surface, away, share);
	};
	// A page background of the opposite scheme cannot share a text color with the surfaces
	const canvasMatches = contrast(ink, colors.background) >= TEXT_CONTRAST;
	const surface2 = raise(0.05);
	const overlay = raise(0.07);
	const sunken = canvasMatches ? mix(colors.surface, colors.background, 0.5) : surface2;
	const surfaces = [colors.surface, surface2, overlay, sunken, ...(canvasMatches ? [colors.background] : [])];

	const text = readableOn(colors.primary, surfaces, TEXT_CONTRAST) ? colors.primary : ink;
	const muted = readableOn(colors.secondary, surfaces, TEXT_CONTRAST) ? colors.secondary : inkMix(colors.surface, ink, 0.7, surfaces, TEXT_CONTRAST);
	// Title and navigation bars are chosen on their own, so their text is checked against them
	const onChrome = (background: string): string => (contrast(colors.primary, background) >= TEXT_CONTRAST ? colors.primary : inkFor(background));

	return {
		...SCHEME_PROPERTIES[scheme],
		"color-scheme": scheme,
		"--mud-palette-text-primary": text,
		"--mud-palette-text-secondary": muted,
		"--mud-palette-appbar-text": onChrome(colors.titleBar),
		"--mud-palette-drawer-text": onChrome(colors.navBar),
		"--mud-palette-drawer-icon": onChrome(colors.navBar),
		"--mud-palette-divider": mix(colors.surface, ink, 0.1),
		"--mud-palette-lines-default": mix(colors.surface, ink, 0.16),
		"--mud-palette-lines-inputs": inkMix(colors.surface, ink, 0.45, surfaces, CONTROL_CONTRAST),
		"--gw-ink": ink,
		"--gw-surface-2": surface2,
		"--gw-surface-overlay": overlay,
		"--gw-surface-sunken": sunken,
		"--gw-surface-code": sunken,
		"--gw-link": text === colors.primary ? "var(--gw-color-primary)" : text,
	};
}

/** Every property `derivedProperties` writes; the names do not depend on the colors. */
const DERIVED_PROPERTY_NAMES = Object.keys(derivedProperties(Object.fromEntries(CUSTOM_COLOR_KEYS.map((key) => [key, BLACK])) as unknown as CustomThemeColors));

/**
 * Applies user supplied colors as CSS custom properties. Values are validated as `#RRGGBB` and written with
 * `style.setProperty`, so nothing is ever parsed as CSS text and no inline `<style>` is needed.
 */
export class CustomThemeStyle {
	readonly #root: HTMLElement;

	public constructor(root: HTMLElement) {
		this.#root = root;
	}

	public static isHexColor(value: unknown): value is string {
		return typeof value === "string" && HEX_COLOR.test(value);
	}

	/** Returns the colors when every field is a valid hex color, otherwise `null`. */
	public static parse(input: unknown): CustomThemeColors | null {
		if (typeof input !== "object" || input === null) {
			return null;
		}
		const record = input as Record<string, unknown>;
		const parsed: Partial<CustomThemeColors> = {};
		for (const key of CUSTOM_COLOR_KEYS) {
			const value = record[key];
			if (!CustomThemeStyle.isHexColor(value)) {
				return null;
			}
			parsed[key] = value.toLowerCase();
		}
		return parsed as CustomThemeColors;
	}

	/** The scheme a theme is shown in: from its custom colors when it has them, otherwise from the catalog. */
	public static schemeOf(id: ThemeId, colors?: CustomThemeColors): ColorScheme {
		if (colors) {
			return schemeOfSurface(colors.surface);
		}
		return THEMES.find((theme) => theme.id === id)?.scheme ?? "dark";
	}

	public static toRgbTriplet(hex: string): string {
		return channels(hex).join(", ");
	}

	public apply(colors: CustomThemeColors): void {
		const parsed = CustomThemeStyle.parse(colors);
		if (!parsed) {
			return;
		}
		for (const key of CUSTOM_COLOR_KEYS) {
			const value = parsed[key];
			for (const target of CUSTOM_COLOR_TARGETS[key]) {
				this.#root.style.setProperty(`--mud-palette-${target}`, value);
			}
			if (ACCENT_KEYS.has(key)) {
				this.#root.style.setProperty(`--mud-palette-${key}-rgb`, CustomThemeStyle.toRgbTriplet(value));
			}
		}
		for (const [name, value] of Object.entries(derivedProperties(parsed))) {
			this.#root.style.setProperty(name, value);
		}
	}

	public clear(): void {
		for (const key of CUSTOM_COLOR_KEYS) {
			for (const target of CUSTOM_COLOR_TARGETS[key]) {
				this.#root.style.removeProperty(`--mud-palette-${target}`);
			}
			if (ACCENT_KEYS.has(key)) {
				this.#root.style.removeProperty(`--mud-palette-${key}-rgb`);
			}
		}
		for (const name of DERIVED_PROPERTY_NAMES) {
			this.#root.style.removeProperty(name);
		}
	}
}
