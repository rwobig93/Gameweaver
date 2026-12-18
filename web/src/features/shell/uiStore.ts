import { create } from "zustand";
import { persist } from "zustand/middleware";

interface UiState {
	/** Desktop navigation shows labels; collapsed it is the 58px icon rail. Persisted in this browser. */
	navExpanded: boolean;
	/** Overlay navigation under 768px. */
	mobileNavOpen: boolean;
	settingsOpen: boolean;
	toggleNavExpanded: () => void;
	setMobileNavOpen: (open: boolean) => void;
	setSettingsOpen: (open: boolean) => void;
}

export const useUiStore = create<UiState>()(
	persist(
		(set) => ({
			navExpanded: false,
			mobileNavOpen: false,
			settingsOpen: false,
			toggleNavExpanded: () => set((state) => ({ navExpanded: !state.navExpanded })),
			setMobileNavOpen: (open) => set({ mobileNavOpen: open }),
			setSettingsOpen: (open) => set({ settingsOpen: open }),
		}),
		{ name: "gw.shell", partialize: (state) => ({ navExpanded: state.navExpanded }) },
	),
);
