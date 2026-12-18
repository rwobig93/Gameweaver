import { createContext, useContext } from "react";
import type { ThemeId } from "./themes";
import type { MotionState } from "./useMotionPreference";

export interface ThemeContextValue {
	themeId: ThemeId;
	/** True once the user picked a theme; false while the OS colour scheme decides. */
	themeChosen: boolean;
	/** Passing `null` returns to following the OS colour scheme. */
	setTheme: (id: ThemeId | null) => void;
	gamerMode: boolean;
	setGamerMode: (enabled: boolean) => void;
	motion: MotionState;
}

export const ThemeContext = createContext<ThemeContextValue | null>(null);

export function useTheme(): ThemeContextValue {
	const value = useContext(ThemeContext);
	if (!value) {
		throw new Error("useTheme must be used inside ThemeProvider");
	}
	return value;
}
