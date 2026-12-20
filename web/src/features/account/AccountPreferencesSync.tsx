import { useQuery } from "@tanstack/react-query";
import { useEffect, useRef } from "react";
import { useUiStore } from "@/features/shell/uiStore";
import { isMotionPreference, isThemeId, useTheme } from "@/features/theme";
import { queryKeys } from "@/lib/api/keys";
import { dateTimeFormat } from "@/lib/format/dateTime";
import { accountApi, type Preferences } from "./api";
import { preferenceSync } from "./preferenceSync";
import { ThemeFile } from "./themeFile";

const SLOT_IDS = ["custom-1", "custom-2", "custom-3"] as const;

/** The look stored in the account, as the theme provider applies it. */
export function snapshotOf(preferences: Preferences) {
	const customColors: Partial<Record<(typeof SLOT_IDS)[number], ReturnType<typeof ThemeFile.toColors>>> = {};
	SLOT_IDS.forEach((id, index) => {
		const stored = ThemeFile.clean(preferences.custom_themes[index]);
		if (stored) {
			customColors[id] = ThemeFile.toColors(stored);
		}
	});
	return {
		theme: isThemeId(preferences.theme) ? preferences.theme : null,
		gamerMode: preferences.gamer_mode,
		motion: isMotionPreference(preferences.motion) ? preferences.motion : ("system" as const),
		customColors,
	};
}

/** Applies the stored display options: spacing density on the document and the zone dates are shown in. */
export function applyDisplay(preferences: Pick<Preferences, "density" | "timezone">, root: HTMLElement = document.documentElement): void {
	root.dataset.density = preferences.density === "compact" ? "compact" : "comfortable";
	dateTimeFormat.setTimeZone(preferences.timezone);
}

/**
 * Mounted once inside the signed-in shell: turns saving on and applies the account's stored look the first time it loads.
 * Later changes flow the other way, from the controls to the account.
 */
export function AccountPreferencesSync() {
	const { hydrate } = useTheme();
	const applied = useRef(false);
	const query = useQuery({ queryKey: queryKeys.account.preferences(), queryFn: () => accountApi.preferences(), retry: false });

	useEffect(() => {
		preferenceSync.enable(true);
		return () => preferenceSync.enable(false);
	}, []);

	useEffect(() => {
		if (query.data && !applied.current) {
			applied.current = true;
			hydrate(snapshotOf(query.data));
			useUiStore.setState({ navExpanded: query.data.drawer_open });
		}
	}, [query.data, hydrate]);

	useEffect(() => {
		if (query.data) {
			applyDisplay(query.data);
		}
		return () => applyDisplay({ density: "comfortable", timezone: null });
	}, [query.data]);

	useEffect(() => {
		let last = useUiStore.getState().navExpanded;
		return useUiStore.subscribe((state) => {
			if (state.navExpanded !== last) {
				last = state.navExpanded;
				preferenceSync.persist({ drawer_open: state.navExpanded });
			}
		});
	}, []);

	return null;
}
