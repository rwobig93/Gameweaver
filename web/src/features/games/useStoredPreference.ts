import { useCallback, useState } from "react";

/** A string preference kept in `localStorage`; storage failures (private mode, quota) leave it in memory only. */
export function useStoredPreference<T extends string>(key: string, allowed: readonly T[], fallback: T): [T, (value: T) => void] {
	const [value, setValue] = useState<T>(() => {
		try {
			const stored = localStorage.getItem(key);
			return allowed.find((candidate) => candidate === stored) ?? fallback;
		} catch {
			return fallback;
		}
	});
	const update = useCallback(
		(next: T) => {
			setValue(next);
			try {
				localStorage.setItem(key, next);
			} catch {
				// Kept in memory for this session
			}
		},
		[key],
	);
	return [value, update];
}
