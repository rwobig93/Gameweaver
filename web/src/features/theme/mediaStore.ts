import { useSyncExternalStore } from "react";

/** Subscribes to a CSS media query; the server snapshot is `false`. */
export function useMediaQuery(query: string): boolean {
	return useSyncExternalStore(
		(notify) => {
			const list = window.matchMedia(query);
			list.addEventListener("change", notify);
			return () => list.removeEventListener("change", notify);
		},
		() => window.matchMedia(query).matches,
		() => false,
	);
}

/** True while the document is hidden (background tab or minimised window). */
export function useDocumentHidden(): boolean {
	return useSyncExternalStore(
		(notify) => {
			document.addEventListener("visibilitychange", notify);
			return () => document.removeEventListener("visibilitychange", notify);
		},
		() => document.visibilityState === "hidden",
		() => false,
	);
}
