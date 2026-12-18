import { useEffect, useState } from "react";

const MAX_TOKEN = 256;

/** Reads `token=` from a URL fragment such as `#token=abc`; `null` when it is missing or oversized. */
export function tokenFromHash(hash: string): string | null {
	const value = new URLSearchParams(hash.replace(/^#/, "")).get("token")?.trim();
	return value && value.length <= MAX_TOKEN ? value : null;
}

/**
 * The emailed token from the URL fragment. The fragment never reaches the server or its logs, and it is removed from the
 * address bar after the first render so it does not stay in the history entry's visible URL.
 */
export function useFragmentToken(): string | null {
	const [token] = useState(() => tokenFromHash(window.location.hash));
	useEffect(() => {
		if (window.location.hash !== "") {
			window.history.replaceState(window.history.state, "", `${window.location.pathname}${window.location.search}`);
		}
	}, []);
	return token;
}
