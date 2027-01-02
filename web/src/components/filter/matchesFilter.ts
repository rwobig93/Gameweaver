/** What one field can be found by; `false`, `null` and `undefined` add nothing. */
export type FilterText = string | number | boolean | null | undefined | readonly FilterText[];

/** The words of the typed text, in lower case. */
export function filterTerms(text: string): string[] {
	return text
		.toLowerCase()
		.split(/\s+/)
		.filter((word) => word !== "");
}

function words(text: FilterText): string[] {
	if (Array.isArray(text)) {
		return text.flatMap(words);
	}
	return typeof text === "string" || typeof text === "number" ? [String(text)] : [];
}

/** True when every term occurs somewhere in `text`; upper and lower case do not matter. */
export function matchesFilter(text: FilterText, terms: readonly string[]): boolean {
	const haystack = words(text).join("\n").toLowerCase();
	return terms.every((term) => haystack.includes(term.toLowerCase()));
}
