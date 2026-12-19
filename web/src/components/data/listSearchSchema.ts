import { z } from "zod";

export const SORT_DIRECTIONS = ["asc", "desc"] as const;
export type SortDirection = (typeof SORT_DIRECTIONS)[number];

export const DEFAULT_PER_PAGE = 50;
export const MAX_PER_PAGE = 200;
export const MAX_TERM_LENGTH = 200;

/** Keys every list page shares; any other key of the schema is a feature filter. */
export const BASE_KEYS = ["q", "sort", "dir", "page", "per_page"] as const;

export interface ListSearchOptions<F extends Record<string, z.ZodType>> {
	/** Sort fields the page offers; an unknown `sort` in the URL falls back to `defaultSort`. */
	sorts: readonly [string, ...string[]];
	defaultSort?: string;
	defaultDir?: SortDirection;
	/** Feature filters by URL key. Invalid values fall back to "not set". */
	filters?: F;
}

export interface BaseListSearch {
	q: string;
	sort: string;
	dir: SortDirection;
	page: number;
	per_page: number;
}

type FilterShape<F extends Record<string, z.ZodType>> = { [K in keyof F]: z.ZodCatch<z.ZodOptional<F[K]>> };

export type ListSearchSchema<F extends Record<string, z.ZodType>> = z.ZodObject<
	{
		q: z.ZodCatch<z.ZodString>;
		sort: z.ZodCatch<z.ZodString>;
		dir: z.ZodCatch<z.ZodEnum<{ asc: "asc"; desc: "desc" }>>;
		page: z.ZodCatch<z.ZodNumber>;
		per_page: z.ZodCatch<z.ZodNumber>;
	} & FilterShape<F>
>;

function wholeNumber(fallback: number, max: number) {
	return z
		.preprocess(
			(value) => (typeof value === "string" && /^\d{1,9}$/.test(value) ? Number(value) : value),
			z
				.number()
				.int()
				.min(1)
				.transform((n) => Math.min(n, max)),
		)
		.catch(fallback) as unknown as z.ZodCatch<z.ZodNumber>;
}

/**
 * Builds the schema of a list page's search params: `q`, `sort`, `dir`, `page`, `per_page` plus feature filters.
 * Parsing never throws; every invalid value becomes its default, so a hand-edited or stale link still opens the page.
 * `schema.parse({})` returns the defaults.
 */
export function listSearchSchema<F extends Record<string, z.ZodType> = Record<never, never>>(options: ListSearchOptions<F>): ListSearchSchema<F> {
	const sorts = options.sorts;
	const defaultSort = options.defaultSort && sorts.includes(options.defaultSort) ? options.defaultSort : sorts[0];
	const filters: Record<string, z.ZodType> = {};
	for (const [key, schema] of Object.entries(options.filters ?? {})) {
		if ((BASE_KEYS as readonly string[]).includes(key)) {
			throw new Error(`"${key}" is reserved by the list search schema`);
		}
		filters[key] = schema.optional().catch(undefined);
	}
	return z.object({
		q: z
			.preprocess((value) => (typeof value === "number" ? String(value) : value), z.string().trim().max(MAX_TERM_LENGTH))
			.catch("") as unknown as z.ZodCatch<z.ZodString>,
		sort: z
			.string()
			.refine((value) => sorts.includes(value))
			.catch(defaultSort),
		dir: z.enum(SORT_DIRECTIONS).catch(options.defaultDir ?? "asc"),
		page: wholeNumber(1, 1_000_000),
		per_page: wholeNumber(DEFAULT_PER_PAGE, MAX_PER_PAGE),
		...filters,
	}) as unknown as ListSearchSchema<F>;
}

/** True when `value` is a set filter value rather than the cleared state. */
export function isSet(value: unknown): boolean {
	return value !== undefined && value !== null && value !== "";
}
