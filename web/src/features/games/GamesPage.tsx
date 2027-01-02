import { keepPreviousData, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { MdGridView, MdTableRows } from "react-icons/md";
import { z } from "zod";
import { type DataColumn, DataTable, type FilterGroup, ListToolbar, listQueryKey, listSearchSchema, Pagination, useListSearch } from "@/components/data";
import { PageHeader, PageLayout } from "@/components/layout";
import { SystemList } from "@/components/status";
import { Badge, Button, Card, EmptyState, ErrorState, SegmentedControl, Skeleton, Switch } from "@/components/ui";
import { ImportExportDialog } from "@/features/profiles/ImportExportDialog";
import { useBreadcrumbs } from "@/features/shell/Breadcrumbs";
import { GuideEmptyState } from "@/features/shell/GuideEmptyState";
import { useCan } from "@/features/shell/useCan";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import { AddFromCatalogDialog } from "./AddFromCatalogDialog";
import { type Game, gamesApi } from "./api";
import { CatalogUpdatesNotice } from "./CatalogUpdatesNotice";
import { CreateGameDialog } from "./CreateGameDialog";
import { GameGrid } from "./GameGrid";
import { isUntested, UntestedBadge, useUntestedEntries } from "./Untested";
import { useStoredPreference } from "./useStoredPreference";

export const gamesSearchSchema = listSearchSchema({
	sorts: ["name", "created_at", "updated_at", "source"],
	defaultSort: "name",
	filters: { source: z.enum(["steam", "manual"]), os: z.enum(["windows", "linux"]), has_servers: z.enum(["true", "false"]) },
});

const VIEWS = ["grid", "table"] as const;
const NAME_MODES = ["shown", "hidden"] as const;

const VIEW_OPTIONS = [
	{ value: "grid", label: "Grid", icon: <MdGridView /> },
	{ value: "table", label: "Table", icon: <MdTableRows /> },
] as const;

function filterGroups(search: Record<string, unknown>): FilterGroup[] {
	const value = (key: string) => (typeof search[key] === "string" ? (search[key] as string) : undefined);
	return [
		{
			key: "source",
			label: "Source",
			value: value("source"),
			options: [
				{ value: "steam", label: "Steam" },
				{ value: "manual", label: "Manual" },
			],
		},
		{
			key: "os",
			label: "System",
			value: value("os"),
			options: [
				{ value: "linux", label: "Linux" },
				{ value: "windows", label: "Windows" },
			],
		},
		{
			key: "has_servers",
			label: "Servers",
			value: value("has_servers"),
			options: [
				{ value: "true", label: "With servers" },
				{ value: "false", label: "Without servers" },
			],
		},
	];
}

const columns = (untested: ReadonlySet<string>): DataColumn<Game>[] => [
	{
		id: "name",
		header: "Name",
		sortField: "name",
		primary: true,
		cell: (game) => (
			<>
				<Link to="/games/$gameId" params={{ gameId: game.id }}>
					{game.name}
				</Link>{" "}
				{isUntested(game, untested) ? <UntestedBadge /> : null}
			</>
		),
	},
	{
		id: "source",
		header: "Source",
		sortField: "source",
		cell: (game) => <Badge tone={game.source_kind === "steam" ? "info" : "neutral"}>{game.source_kind}</Badge>,
	},
	{ id: "os", header: "Systems", cell: (game) => <SystemList game={game} /> },
	{ id: "version", header: "Latest version", cell: (game) => game.latest_version || "-" },
	{ id: "updated", header: "Updated", sortField: "updated_at", cell: (game) => formatDateTime(game.updated_at) },
];

/** The games catalog as a poster grid or a table, with filters kept in the URL. */
export function GamesPage() {
	const breadcrumbs = useBreadcrumbs();
	const controls = useListSearch(gamesSearchSchema);
	const { search } = controls;
	const navigate = useNavigate();
	const client = useQueryClient();
	const mayManage = useCan()("game.manage");
	const untested = useUntestedEntries();
	const [view, setView] = useStoredPreference("gw.games-view", VIEWS, "grid");
	const [names, setNames] = useStoredPreference("gw.games-names", NAME_MODES, "shown");

	const query = useQuery({
		queryKey: listQueryKey(queryKeys.catalog.games(), search),
		queryFn: () => gamesApi.list(search),
		placeholderData: keepPreviousData,
	});
	const error = query.isError ? describeError(query.error) : null;
	const games = query.data?.items;
	const empty = (
		<GuideEmptyState
			guide="docs/user/games.md"
			title="No games"
			description="Add games from the catalog, create one, import a bundle or run the Steam sync"
		/>
	);

	return (
		<PageLayout>
			<PageHeader
				title="Games"
				breadcrumbs={breadcrumbs}
				actions={
					<>
						<Button asChild intent="neutral">
							<a href="/api/v1/games/export.csv" download="games.csv">
								Export CSV
							</a>
						</Button>
						{mayManage ? (
							<>
								<ImportExportDialog
									subject="game"
									trigger={<Button intent="neutral">Import</Button>}
									onImported={() => void client.invalidateQueries({ queryKey: queryKeys.catalog.games() })}
								/>
								<AddFromCatalogDialog onAdded={(game) => void navigate({ to: "/games/$gameId", params: { gameId: game.id } })} />
								<CreateGameDialog onCreated={(game) => void navigate({ to: "/games/$gameId", params: { gameId: game.id } })} />
							</>
						) : null}
					</>
				}
			/>
			<CatalogUpdatesNotice />
			<ListToolbar
				searchLabel="Search games"
				text={controls.text}
				onTextChange={controls.setText}
				filters={filterGroups(search)}
				onFilterChange={controls.setFilter}
				end={
					<>
						{view === "grid" ? (
							<Switch label="Show names" checked={names === "shown"} onCheckedChange={(checked) => setNames(checked ? "shown" : "hidden")} />
						) : null}
						<SegmentedControl label="View" options={VIEW_OPTIONS} value={view} onChange={setView} />
					</>
				}
			/>
			{view === "table" ? (
				<DataTable
					label="Games"
					columns={columns(untested)}
					rows={games}
					rowKey={(game) => game.id}
					loading={query.isPending}
					fetching={query.isFetching}
					error={error}
					onRetry={() => void query.refetch()}
					sort={{ field: search.sort, dir: search.dir }}
					onSort={controls.toggleSort}
					filtered={controls.filtered}
					onClearFilters={controls.clearFilters}
					empty={empty}
					viewKey={JSON.stringify(search)}
				/>
			) : query.isPending ? (
				<Card role="status" aria-label="Loading games">
					<Skeleton shape="block" />
				</Card>
			) : error ? (
				<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />
			) : games && games.length > 0 ? (
				<GameGrid games={games} showNames={names === "shown"} untested={untested} />
			) : controls.filtered ? (
				<EmptyState
					title="No matching games"
					description="No game matches the search or filters."
					action={
						<Button intent="neutral" onClick={controls.clearFilters}>
							Clear filters
						</Button>
					}
				/>
			) : (
				empty
			)}
			<Pagination page={search.page} perPage={search.per_page} total={query.data?.total ?? 0} onPageChange={controls.setPage} />
		</PageLayout>
	);
}
