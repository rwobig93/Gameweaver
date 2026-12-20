import type { CustomThemeColors } from "@/features/theme";
import type { ApiCustomTheme } from "./api";

export const THEME_FILE_KIND = "gameweaver-theme";
export const THEME_FILE_VERSION = 1;
export const THEME_FILE_NAME = "gameweaver-theme.json";
/** Import files are small; anything larger is refused before parsing. */
export const MAX_THEME_FILE_BYTES = 16 * 1024;

export type AccountTheme = ApiCustomTheme;

export const COLOR_FIELDS = [
	{ key: "primary", label: "Primary" },
	{ key: "secondary", label: "Secondary" },
	{ key: "tertiary", label: "Tertiary" },
	{ key: "surface", label: "Surface" },
	{ key: "background", label: "Background" },
	{ key: "title_bar", label: "Title bar" },
	{ key: "nav_bar", label: "Navigation bar" },
	{ key: "success", label: "Success" },
	{ key: "error", label: "Error" },
	{ key: "info", label: "Info" },
	{ key: "warning", label: "Warning" },
] as const satisfies readonly { key: keyof AccountTheme; label: string }[];

export type ColorKey = (typeof COLOR_FIELDS)[number]["key"];

const HEX = /^#[0-9a-fA-F]{6}$/;
const MAX_NAME = 40;

export interface ThemeFileDocument {
	kind: typeof THEME_FILE_KIND;
	schema_version: typeof THEME_FILE_VERSION;
	theme: AccountTheme;
}

export type ThemeParseResult = { ok: true; theme: AccountTheme } | { ok: false; error: string };

/** Reading, checking and writing the theme interchange file. Colours are only accepted as `#RRGGBB`. */
class ThemeFileCodec {
	public isHex(value: unknown): value is string {
		return typeof value === "string" && HEX.test(value);
	}

	/** A theme with every field checked, lowercase colours and a trimmed name; `null` for anything else. */
	public clean(input: unknown): AccountTheme | null {
		if (typeof input !== "object" || input === null) {
			return null;
		}
		const record = input as Record<string, unknown>;
		const name = typeof record.name === "string" ? record.name.trim() : "";
		if (name.length === 0 || name.length > MAX_NAME || /\p{Cc}/u.test(name)) {
			return null;
		}
		const theme: Record<string, string> = { name };
		for (const { key } of COLOR_FIELDS) {
			const value = record[key];
			if (!this.isHex(value)) {
				return null;
			}
			theme[key] = value.toLowerCase();
		}
		return theme as unknown as AccountTheme;
	}

	public export(theme: AccountTheme): ThemeFileDocument {
		return { kind: THEME_FILE_KIND, schema_version: THEME_FILE_VERSION, theme };
	}

	/** Checks the kind, the version, the name and every colour; unknown fields are ignored, never kept. */
	public parse(text: string): ThemeParseResult {
		if (text.length > MAX_THEME_FILE_BYTES) {
			return { ok: false, error: "The file is too large to be a theme." };
		}
		let value: unknown;
		try {
			value = JSON.parse(text);
		} catch {
			return { ok: false, error: "The file is not valid JSON." };
		}
		if (typeof value !== "object" || value === null || (value as Record<string, unknown>).kind !== THEME_FILE_KIND) {
			return { ok: false, error: "This is not a Gameweaver theme file." };
		}
		if ((value as Record<string, unknown>).schema_version !== THEME_FILE_VERSION) {
			return { ok: false, error: "This theme file version is not supported." };
		}
		const theme = this.clean((value as Record<string, unknown>).theme);
		return theme ? { ok: true, theme } : { ok: false, error: "The theme needs a name of 1 to 40 characters and every colour as #RRGGBB." };
	}

	/** The colours the shell applies for a custom theme. */
	public toColors(theme: AccountTheme): CustomThemeColors {
		return {
			primary: theme.primary,
			secondary: theme.secondary,
			tertiary: theme.tertiary,
			surface: theme.surface,
			background: theme.background,
			titleBar: theme.title_bar,
			navBar: theme.nav_bar,
			success: theme.success,
			info: theme.info,
			warning: theme.warning,
			error: theme.error,
		};
	}

	/** A starting point for an empty slot. */
	public blank(name: string): AccountTheme {
		return {
			name,
			primary: "#7e6fff",
			secondary: "#ff4081",
			tertiary: "#1ec8c8",
			surface: "#1e1e2d",
			background: "#1a1a27",
			title_bar: "#1a1a27",
			nav_bar: "#1a1a27",
			success: "#0bba83",
			error: "#f64e62",
			info: "#4a86ff",
			warning: "#ffa800",
		};
	}
}

export const ThemeFile = new ThemeFileCodec();

/** WCAG contrast between two `#RRGGBB` colours. */
class ContrastChecker {
	public readonly MINIMUM = 4.5;

	#luminance(hex: string): number {
		const channel = (offset: number): number => {
			const value = Number.parseInt(hex.slice(offset, offset + 2), 16) / 255;
			return value <= 0.03928 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
		};
		return 0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5);
	}

	public ratio(first: string, second: string): number {
		const [a, b] = [this.#luminance(first), this.#luminance(second)];
		return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
	}

	/** Pairs of text and background the interface draws that fall below 4.5:1. */
	public warnings(theme: AccountTheme): string[] {
		const pairs: readonly [string, string, string, string][] = [
			["Primary text", theme.primary, "background", theme.background],
			["Primary text", theme.primary, "surface", theme.surface],
			["Primary text", theme.primary, "title bar", theme.title_bar],
			["Primary text", theme.primary, "navigation bar", theme.nav_bar],
			["Secondary text", theme.secondary, "background", theme.background],
			["Secondary text", theme.secondary, "surface", theme.surface],
		];
		return pairs.flatMap(([text, foreground, place, background]) => {
			const ratio = this.ratio(foreground, background);
			return ratio < this.MINIMUM ? [`${text} on the ${place} has a contrast of ${ratio.toFixed(1)}:1; 4.5:1 is needed to read it comfortably.`] : [];
		});
	}
}

export const Contrast = new ContrastChecker();
