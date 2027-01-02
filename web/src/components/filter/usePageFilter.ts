import { use, useMemo, useState, useSyncExternalStore } from "react";
import { PageFilterContext } from "./context";
import { type FilterText, filterTerms, matchesFilter } from "./matchesFilter";
import { FilterRegistry } from "./registry";

export interface PageFilter {
	/** The typed text. It stays in component state: never in the address, storage, a log or a request. */
	text: string;
	setText: (text: string) => void;
	/** True while something is typed. */
	active: boolean;
	/** True when every typed word occurs in `values`, and always while nothing is typed. */
	matches: (values: FilterText) => boolean;
	registry: FilterRegistry;
}

/** The state of one page's filter bar; pass it to `PageFilterBar` and `PageFilterScope`. */
export function usePageFilter(): PageFilter {
	const [text, setText] = useState("");
	const [registry] = useState(() => new FilterRegistry());
	return useMemo(() => {
		const terms = filterTerms(text);
		return { text, setText, active: terms.length > 0, matches: (values) => matchesFilter(values, terms), registry };
	}, [text, registry]);
}

const unsubscribed = () => () => undefined;

/** How many changed fields are out of sight, for the save bar. Pass the page's filter when calling from outside its scope. */
export function useHiddenChanges(filter?: PageFilter): number {
	const page = use(PageFilterContext);
	const registry = (filter ?? page?.filter)?.registry;
	return useSyncExternalStore(registry?.subscribe ?? unsubscribed, () => registry?.hiddenChanges() ?? 0);
}
