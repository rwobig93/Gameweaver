import { useQuery } from "@tanstack/react-query";
import { Badge } from "@/components/ui";
import { queryKeys } from "@/lib/api/keys";
import { type CatalogEntry, catalogApi } from "./catalogApi";

export const UNTESTED_EXPLANATION = "Untested: nobody has run a server with this catalog entry yet, so some of its settings may be wrong";

export function UntestedBadge() {
	return <Badge tone="warning">Untested</Badge>;
}

/**
 * The games of the catalog. Views that only mark or explain something with it stay as they are while it loads or when
 * it cannot be read, which is `undefined`.
 */
export function useCatalogEntries(): readonly CatalogEntry[] | undefined {
	const query = useQuery({ queryKey: queryKeys.catalog.builtins(), queryFn: () => catalogApi.entries(), retry: false });
	return query.data;
}

/** Whether `game` follows one of the entries nobody ran, as {@link useUntestedEntries} gives them. */
export function isUntested(game: { catalog_entry_id: string | null }, untested: ReadonlySet<string>): boolean {
	return game.catalog_entry_id !== null && untested.has(game.catalog_entry_id);
}

/** Ids of the entries nobody ran, for {@link isUntested}. */
export function useUntestedEntries(): ReadonlySet<string> {
	return new Set((useCatalogEntries() ?? []).filter((entry) => !entry.tested).map((entry) => entry.id));
}
