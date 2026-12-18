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

/** Theme catalogue; the palette values live in `styles/themes.css`. */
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

/** User-editable colours of a custom theme; every value is a `#RRGGBB` string. */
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

/** Accent colours that also need a `-rgb` triplet variable for `rgba(var(...), alpha)` usage. */
const ACCENT_KEYS = new Set<CustomColorKey>(["primary", "secondary", "tertiary", "info", "success", "warning", "error"]);

/** Palette variables each custom colour drives. Text and chrome follow the accent colours, as in the original themes. */
const CUSTOM_COLOR_TARGETS: Record<CustomColorKey, readonly string[]> = {
	primary: ["primary", "text-primary", "drawer-text", "drawer-icon", "appbar-text"],
	secondary: ["secondary", "text-secondary"],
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

/**
 * Applies user supplied colours as CSS custom properties. Values are validated as `#RRGGBB` and written with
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

	/** Returns the colours when every field is a valid hex colour, otherwise `null`. */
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

	public static toRgbTriplet(hex: string): string {
		const channels = [1, 3, 5].map((offset) => Number.parseInt(hex.slice(offset, offset + 2), 16));
		return channels.join(", ");
	}

	public apply(colors: CustomThemeColors): void {
		for (const key of CUSTOM_COLOR_KEYS) {
			const value = colors[key];
			if (!CustomThemeStyle.isHexColor(value)) {
				continue;
			}
			for (const target of CUSTOM_COLOR_TARGETS[key]) {
				this.#root.style.setProperty(`--mud-palette-${target}`, value);
			}
			if (ACCENT_KEYS.has(key)) {
				this.#root.style.setProperty(`--mud-palette-${key}-rgb`, CustomThemeStyle.toRgbTriplet(value));
			}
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
	}
}
