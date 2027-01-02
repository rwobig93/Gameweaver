import { type ReactNode, useCallback, useEffect, useMemo, useState } from "react";
import { useMediaQuery } from "./mediaStore";
import { PreferenceStore } from "./preferenceStore";
import { type CustomColorMap, ThemeContext, type ThemeContextValue, type ThemePersistPatch, type ThemeSnapshot } from "./themeContext";
import {
	type CustomThemeColors,
	type CustomThemeId,
	CustomThemeStyle,
	DEFAULT_DARK_THEME,
	DEFAULT_LIGHT_THEME,
	isCustomThemeId,
	isThemeId,
	type MotionPreference,
	type ThemeId,
} from "./themes";
import { useMotionPreference } from "./useMotionPreference";

const THEME_STORE = new PreferenceStore<ThemeId>("gw.theme", isThemeId);
const GAMER_STORE = new PreferenceStore<"on">("gw.gamer", (value): value is "on" => value === "on");
const CUSTOM_KEY = "gw.custom-themes";
const CUSTOM_IDS: readonly CustomThemeId[] = ["custom-1", "custom-2", "custom-3"];

/** Reads the cached custom colors, dropping any entry that is not a full set of valid hex colors. */
function readCustomCache(): CustomColorMap {
	try {
		const raw = window.localStorage.getItem(CUSTOM_KEY);
		const parsed: unknown = raw ? JSON.parse(raw) : null;
		if (typeof parsed !== "object" || parsed === null) {
			return {};
		}
		const result: CustomColorMap = {};
		for (const id of CUSTOM_IDS) {
			const colors = CustomThemeStyle.parse((parsed as Record<string, unknown>)[id]);
			if (colors) {
				result[id] = colors;
			}
		}
		return result;
	} catch {
		return {};
	}
}

function writeCustomCache(colors: CustomColorMap): void {
	try {
		window.localStorage.setItem(CUSTOM_KEY, JSON.stringify(colors));
	} catch {
		// Storage can be unavailable; the colors then last for the session only
	}
}

export interface ThemeProviderProps {
	children: ReactNode;
	/** Colors for the custom themes before the account's own arrive; themes without an entry keep the stylesheet defaults. */
	customColors?: Partial<Record<CustomThemeId, CustomThemeColors>>;
	/** Called with changes the user makes on this device so they can be saved to the account. */
	onPersist?: (patch: ThemePersistPatch) => void;
}

/** Writes `data-theme`, `data-scheme`, `data-gamer`, `data-motion` and `data-hidden` on `<html>` and exposes the controls. */
export function ThemeProvider({ children, customColors: initialColors, onPersist }: ThemeProviderProps) {
	const [chosen, setChosen] = useState<ThemeId | null>(() => THEME_STORE.read());
	const [gamerMode, setGamerModeState] = useState<boolean>(() => GAMER_STORE.read() === "on");
	const [customColors, setCustomColorsState] = useState<CustomColorMap>(() => ({ ...initialColors, ...readCustomCache() }));
	const prefersLight = useMediaQuery("(prefers-color-scheme: light)");
	const motion = useMotionPreference();
	const setMotionPreference = motion.setPreference;

	const themeId: ThemeId = chosen ?? (prefersLight ? DEFAULT_LIGHT_THEME : DEFAULT_DARK_THEME);
	const customForTheme = isCustomThemeId(themeId) ? customColors[themeId] : undefined;

	const scheme = CustomThemeStyle.schemeOf(themeId, customForTheme);

	useEffect(() => {
		const root = document.documentElement;
		root.dataset.theme = themeId;
		root.dataset.scheme = scheme;
		root.dataset.motion = motion.preference;
		root.toggleAttribute("data-gamer", gamerMode);
		root.toggleAttribute("data-hidden", motion.paused);
	}, [themeId, scheme, gamerMode, motion.preference, motion.paused]);

	useEffect(() => {
		const style = new CustomThemeStyle(document.documentElement);
		style.clear();
		if (customForTheme) {
			style.apply(customForTheme);
		}
		return () => style.clear();
	}, [customForTheme]);

	const setCustomColors = useCallback((colors: CustomColorMap) => {
		writeCustomCache(colors);
		setCustomColorsState(colors);
	}, []);

	const hydrate = useCallback(
		(snapshot: ThemeSnapshot) => {
			THEME_STORE.write(snapshot.theme);
			setChosen(snapshot.theme);
			GAMER_STORE.write(snapshot.gamerMode ? "on" : null);
			setGamerModeState(snapshot.gamerMode);
			setMotionPreference(snapshot.motion);
			setCustomColors(snapshot.customColors);
		},
		[setCustomColors, setMotionPreference],
	);

	const value = useMemo<ThemeContextValue>(
		() => ({
			themeId,
			themeChosen: chosen !== null,
			setTheme: (id) => {
				THEME_STORE.write(id);
				setChosen(id);
				onPersist?.({ theme: id });
			},
			gamerMode,
			setGamerMode: (enabled) => {
				GAMER_STORE.write(enabled ? "on" : null);
				setGamerModeState(enabled);
				onPersist?.({ gamer_mode: enabled });
			},
			motion: {
				...motion,
				setPreference: (preference: MotionPreference) => {
					motion.setPreference(preference);
					onPersist?.({ motion: preference });
				},
			},
			customColors,
			setCustomColors,
			hydrate,
		}),
		[themeId, chosen, gamerMode, motion, customColors, setCustomColors, hydrate, onPersist],
	);

	return <ThemeContext.Provider value={value}>{children}</ThemeContext.Provider>;
}
