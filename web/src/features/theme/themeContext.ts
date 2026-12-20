import { createContext, useContext } from "react";
import type { CustomThemeColors, CustomThemeId, MotionPreference, ThemeId } from "./themes";
import type { MotionState } from "./useMotionPreference";

export type CustomColorMap = Partial<Record<CustomThemeId, CustomThemeColors>>;

/** What the account stores about the look of the interface; applied without being sent back. */
export interface ThemeSnapshot {
	theme: ThemeId | null;
	gamerMode: boolean;
	motion: MotionPreference;
	customColors: CustomColorMap;
}

/** A change the user made on this device, to be saved to the account. */
export interface ThemePersistPatch {
	theme?: ThemeId | null;
	gamer_mode?: boolean;
	motion?: MotionPreference;
}

export interface ThemeContextValue {
	themeId: ThemeId;
	/** True once the user picked a theme; false while the OS colour scheme decides. */
	themeChosen: boolean;
	/** Passing `null` returns to following the OS colour scheme. */
	setTheme: (id: ThemeId | null) => void;
	gamerMode: boolean;
	setGamerMode: (enabled: boolean) => void;
	motion: MotionState;
	/** Colours of the custom themes in use; slots without an entry keep the stylesheet defaults. */
	customColors: CustomColorMap;
	/** Replaces the custom colours, for example after saving or previewing them; cached in this browser. */
	setCustomColors: (colors: CustomColorMap) => void;
	/** Applies the account's stored look; the browser keeps a copy so the next load starts right. */
	hydrate: (snapshot: ThemeSnapshot) => void;
}

export const ThemeContext = createContext<ThemeContextValue | null>(null);

export function useTheme(): ThemeContextValue {
	const value = useContext(ThemeContext);
	if (!value) {
		throw new Error("useTheme must be used inside ThemeProvider");
	}
	return value;
}
