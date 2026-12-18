import { useState } from "react";
import { useDocumentHidden, useMediaQuery } from "./mediaStore";
import { PreferenceStore } from "./preferenceStore";
import { isMotionPreference, type MotionPreference } from "./themes";

const STORE = new PreferenceStore<MotionPreference>("gw.motion", isMotionPreference);

export interface MotionState {
	/** The user's choice: follow the OS, always reduce, or always animate. */
	preference: MotionPreference;
	setPreference: (preference: MotionPreference) => void;
	/** True when animations must be disabled after combining the choice with the OS setting. */
	reduced: boolean;
	/** True while the tab is hidden so decorative animations can pause. */
	paused: boolean;
}

/** Motion preference persisted in this browser until account preferences exist. */
export function useMotionPreference(): MotionState {
	const [preference, setPreferenceState] = useState<MotionPreference>(() => STORE.read() ?? "system");
	const systemReduced = useMediaQuery("(prefers-reduced-motion: reduce)");
	const paused = useDocumentHidden();

	const setPreference = (next: MotionPreference): void => {
		STORE.write(next === "system" ? null : next);
		setPreferenceState(next);
	};

	const reduced = preference === "reduced" || (preference === "system" && systemReduced);
	return { preference, setPreference, reduced, paused };
}
