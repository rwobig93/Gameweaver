import { useCallback, useMemo, useState } from "react";

export interface SectionState {
	isOpen: (id: string) => boolean;
	set: (id: string, open: boolean) => void;
	/** Opens or closes all of `ids`. */
	setAll: (ids: readonly string[], open: boolean) => void;
}

function storageKey(page: string): string {
	return `gw.sections.${page}`;
}

function load(page: string): ReadonlySet<string> {
	try {
		const stored: unknown = JSON.parse(window.sessionStorage.getItem(storageKey(page)) ?? "[]");
		return new Set(Array.isArray(stored) ? stored.filter((id): id is string => typeof id === "string") : []);
	} catch {
		return new Set();
	}
}

function store(page: string, open: ReadonlySet<string>): void {
	try {
		window.sessionStorage.setItem(storageKey(page), JSON.stringify([...open]));
	} catch {
		// Without storage the sections still open, until the page is left
	}
}

/** Which sections of a page are open: all closed at first, and what was opened stays open for the browser session. */
export function useSectionState(page: string): SectionState {
	const [open, setOpen] = useState(() => load(page));
	const setAll = useCallback(
		(ids: readonly string[], value: boolean) => {
			setOpen((current) => {
				if (ids.every((id) => current.has(id) === value)) {
					return current;
				}
				const next = new Set(current);
				for (const id of ids) {
					if (value) {
						next.add(id);
					} else {
						next.delete(id);
					}
				}
				store(page, next);
				return next;
			});
		},
		[page],
	);
	const set = useCallback((id: string, value: boolean) => setAll([id], value), [setAll]);
	return useMemo(() => ({ isOpen: (id: string) => open.has(id), set, setAll }), [open, set, setAll]);
}
