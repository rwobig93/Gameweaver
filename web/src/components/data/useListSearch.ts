import type { QueryKey } from "@tanstack/react-query";
import { useRouter, useSearch } from "@tanstack/react-router";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { z } from "zod";
import { BASE_KEYS, type BaseListSearch, isSet, type SortDirection } from "./listSearchSchema";

export const SEARCH_DEBOUNCE_MS = 300;

export type ListSearch = BaseListSearch & Record<string, unknown>;

/**
 * The query-string object of the REST list endpoints: `q`, `sort`, `dir`, `page`, `per_page` and `filter[key]`.
 * The server answers 400 to a filter key it does not list, so `filterKeys` limits the filters that are sent.
 */
export function toListQuery(search: ListSearch, filterKeys?: readonly string[]): Record<string, string | number> {
	const query: Record<string, string | number> = { sort: search.sort, dir: search.dir, page: search.page, per_page: search.per_page };
	if (search.q) {
		query.q = search.q;
	}
	for (const [key, value] of Object.entries(search)) {
		if (!(BASE_KEYS as readonly string[]).includes(key) && (filterKeys === undefined || filterKeys.includes(key)) && isSet(value)) {
			query[`filter[${key}]`] = String(value);
		}
	}
	return query;
}

/** Query key for one view of a list: the feature's key factory result plus every search value, so each URL state caches separately. */
export function listQueryKey(base: QueryKey, search: ListSearch): QueryKey {
	return [...base, "list", toListQuery(search)];
}

export interface ListSearchControls<S extends ListSearch> {
	/** Committed state, parsed from the URL. */
	search: S;
	/** Search box text; follows typing immediately while the URL write is debounced. */
	text: string;
	setText: (text: string) => void;
	/** Sets or clears (`undefined`) one feature filter; pushes a history entry and returns to page 1. */
	setFilter: (key: string, value: unknown) => void;
	/** Sorts by `field`; selecting the active field flips the direction. */
	toggleSort: (field: string) => void;
	setPage: (page: number) => void;
	setPerPage: (perPage: number) => void;
	/** Clears the search term and every filter in one history entry. */
	clearFilters: () => void;
	/** True when a search term or any filter is set. */
	filtered: boolean;
}

/**
 * Reads and writes a list page's search params. Typing in the search box replaces the history entry after a pause;
 * filter, sort and page changes push one, so Back restores the previous view and the URL can be shared.
 * Values equal to the schema defaults are left out of the URL.
 */
export function useListSearch<S extends ListSearch>(
	schema: z.ZodType<S> & { shape: Record<string, unknown> },
	debounceMs: number = SEARCH_DEBOUNCE_MS,
): ListSearchControls<S> {
	const router = useRouter();
	const raw = useSearch({ strict: false }) as unknown;
	const search = useMemo(() => schema.parse(raw), [schema, raw]);
	const defaults = useMemo(() => schema.parse({}), [schema]);

	const write = useCallback(
		(patch: Record<string, unknown>, replace: boolean) => {
			const current = schema.parse(router.state.location.search) as Record<string, unknown>;
			const merged: Record<string, unknown> = { ...current, ...patch };
			if (!("page" in patch)) {
				merged.page = 1;
			}
			const next: Record<string, unknown> = {};
			for (const [key, value] of Object.entries(merged)) {
				if (isSet(value) && value !== (defaults as Record<string, unknown>)[key]) {
					next[key] = value;
				}
			}
			void router.navigate({ search: next as never, replace });
		},
		[router, schema, defaults],
	);

	const [draft, setDraft] = useState({ text: search.q, basis: search.q });
	if (draft.basis !== search.q) {
		setDraft({ text: search.q, basis: search.q });
	}

	const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
	const typed = useRef("");
	useEffect(
		() => () => {
			if (timer.current) {
				clearTimeout(timer.current);
			}
		},
		[],
	);

	const setText = useCallback(
		(text: string) => {
			setDraft((previous) => ({ ...previous, text }));
			typed.current = text;
			if (timer.current) {
				clearTimeout(timer.current);
			}
			timer.current = setTimeout(() => {
				timer.current = null;
				write({ q: text.trim() }, true);
			}, debounceMs);
		},
		[write, debounceMs],
	);

	/** Stops the debounce and returns the typed term so an explicit change commits it with its own write. */
	const flush = useCallback((): Record<string, unknown> => {
		if (!timer.current) {
			return {};
		}
		clearTimeout(timer.current);
		timer.current = null;
		return { q: typed.current.trim() };
	}, []);

	const filterKeys = Object.keys(schema.shape).filter((key) => !(BASE_KEYS as readonly string[]).includes(key));
	const filtered = isSet(search.q) || filterKeys.some((key) => isSet(search[key]));

	return {
		search,
		text: draft.text,
		setText,
		setFilter: (key, value) => {
			write({ ...flush(), [key]: value }, false);
		},
		toggleSort: (field) => {
			const dir: SortDirection = search.sort === field && search.dir === "asc" ? "desc" : "asc";
			write({ ...flush(), sort: field, dir }, false);
		},
		setPage: (page) => write({ ...flush(), page }, false),
		setPerPage: (perPage) => write({ ...flush(), per_page: perPage }, false),
		clearFilters: () => {
			flush();
			setDraft((previous) => ({ ...previous, text: "" }));
			write({ q: "", ...Object.fromEntries(filterKeys.map((key) => [key, undefined])) }, false);
		},
		filtered,
	};
}
