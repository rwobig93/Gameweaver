import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { z } from "zod";
import { EmptyState } from "@/components/ui";
import { type DataColumn, DataTable } from "./DataTable";
import { type FilterGroup, ListToolbar } from "./ListToolbar";
import { listSearchSchema } from "./listSearchSchema";
import { Pagination } from "./Pagination";
import { type ListSearch, listQueryKey, useListSearch } from "./useListSearch";

interface PreviewProfile {
	id: string;
	name: string;
	game: string;
	players: number;
}

const GAMES = ["Conan Exiles", "Valheim", "Minecraft"];
const PROFILES: PreviewProfile[] = Array.from({ length: 45 }, (_, index) => ({
	id: `p${index}`,
	name: `${GAMES[index % GAMES.length]} profile ${String(index + 1).padStart(2, "0")}`,
	game: GAMES[index % GAMES.length] ?? "",
	players: (index * 7) % 32,
}));

export const previewSearchSchema = listSearchSchema({ sorts: ["name", "players"], filters: { game: z.enum(GAMES) }, defaultSort: "name" });

function load(search: ListSearch): { items: PreviewProfile[]; total: number } {
	const term = search.q.toLowerCase();
	const matching = PROFILES.filter((p) => p.name.toLowerCase().includes(term) && (!search.game || p.game === search.game));
	const sign = search.dir === "asc" ? 1 : -1;
	matching.sort((a, b) => sign * (search.sort === "players" ? a.players - b.players : a.name.localeCompare(b.name)));
	const start = (search.page - 1) * search.per_page;
	return { items: matching.slice(start, start + search.per_page), total: matching.length };
}

const COLUMNS: DataColumn<PreviewProfile>[] = [
	{ id: "name", header: "Name", sortField: "name", primary: true, cell: (row) => row.name },
	{ id: "game", header: "Game", cell: (row) => row.game },
	{ id: "players", header: "Players", sortField: "players", align: "end", cell: (row) => row.players },
];

const FILTERS = (value: string | undefined): FilterGroup[] => [
	{ key: "game", label: "Game", value, options: GAMES.map((game) => ({ value: game, label: game })) },
];

/** Development reference for the list pattern; list pages follow the same shape with their API query in place of `load`. */
export function ListPreview() {
	const controls = useListSearch(previewSearchSchema);
	const { search } = controls;
	const query = useQuery({
		queryKey: listQueryKey(["list-preview"], search),
		queryFn: () => load(search),
		placeholderData: keepPreviousData,
	});

	return (
		<>
			<h1>List preview</h1>
			<ListToolbar
				text={controls.text}
				onTextChange={controls.setText}
				filters={FILTERS(typeof search.game === "string" ? search.game : undefined)}
				onFilterChange={controls.setFilter}
			/>
			<DataTable
				label="Profiles"
				columns={COLUMNS}
				rows={query.data?.items}
				rowKey={(row) => row.id}
				loading={query.isPending}
				fetching={query.isFetching}
				sort={{ field: search.sort, dir: search.dir }}
				onSort={controls.toggleSort}
				filtered={controls.filtered}
				onClearFilters={controls.clearFilters}
				empty={<EmptyState title="No profiles" description="Create a profile to get started." />}
				viewKey={JSON.stringify(search)}
			/>
			<Pagination page={search.page} perPage={search.per_page} total={query.data?.total ?? 0} onPageChange={controls.setPage} />
		</>
	);
}
