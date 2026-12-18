import { type ReactNode, useEffect, useState } from "react";
import { useMediaQuery } from "./mediaStore";
import { PreferenceStore } from "./preferenceStore";
import { ThemeContext, type ThemeContextValue } from "./themeContext";
import {
	type CustomThemeColors,
	type CustomThemeId,
	CustomThemeStyle,
	DEFAULT_DARK_THEME,
	DEFAULT_LIGHT_THEME,
	isCustomThemeId,
	isThemeId,
	type ThemeId,
} from "./themes";
import { useMotionPreference } from "./useMotionPreference";

const THEME_STORE = new PreferenceStore<ThemeId>("gw.theme", isThemeId);
const GAMER_STORE = new PreferenceStore<"on">("gw.gamer", (value): value is "on" => value === "on");

export interface ThemeProviderProps {
	children: ReactNode;
	/** Saved colours for the custom themes; themes without an entry keep the stylesheet defaults. */
	customColors?: Partial<Record<CustomThemeId, CustomThemeColors>>;
}

/** Writes `data-theme`, `data-gamer`, `data-motion` and `data-hidden` on `<html>` and exposes the controls. */
export function ThemeProvider({ children, customColors }: ThemeProviderProps) {
	const [chosen, setChosen] = useState<ThemeId | null>(() => THEME_STORE.read());
	const [gamerMode, setGamerModeState] = useState<boolean>(() => GAMER_STORE.read() === "on");
	const prefersLight = useMediaQuery("(prefers-color-scheme: light)");
	const motion = useMotionPreference();

	const themeId: ThemeId = chosen ?? (prefersLight ? DEFAULT_LIGHT_THEME : DEFAULT_DARK_THEME);
	const customForTheme = isCustomThemeId(themeId) ? customColors?.[themeId] : undefined;

	useEffect(() => {
		const root = document.documentElement;
		root.dataset.theme = themeId;
		root.dataset.motion = motion.preference;
		root.toggleAttribute("data-gamer", gamerMode);
		root.toggleAttribute("data-hidden", motion.paused);
	}, [themeId, gamerMode, motion.preference, motion.paused]);

	useEffect(() => {
		const style = new CustomThemeStyle(document.documentElement);
		style.clear();
		if (customForTheme) {
			style.apply(customForTheme);
		}
		return () => style.clear();
	}, [customForTheme]);

	const value: ThemeContextValue = {
		themeId,
		themeChosen: chosen !== null,
		setTheme: (id) => {
			THEME_STORE.write(id);
			setChosen(id);
		},
		gamerMode,
		setGamerMode: (enabled) => {
			GAMER_STORE.write(enabled ? "on" : null);
			setGamerModeState(enabled);
		},
		motion,
	};

	return <ThemeContext.Provider value={value}>{children}</ThemeContext.Provider>;
}
