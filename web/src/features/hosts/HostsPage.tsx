import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { MdGridView, MdTableRows } from "react-icons/md";
import { z } from "zod";
import { CardGrid, type FilterGroup, ListToolbar, listQueryKey, listSearchSchema, Pagination, useListSearch } from "@/components/data";
import { PageHeader, PageLayout } from "@/components/layout";
import { Button, Card, EmptyState, ErrorState, SegmentedControl, Skeleton } from "@/components/ui";
import { useStoredPreference } from "@/features/games/useStoredPreference";
import { useBreadcrumbs } from "@/features/shell/Breadcrumbs";
import { GuideEmptyState } from "@/features/shell/GuideEmptyState";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { AddHostDialog } from "./AddHostDialog";
import { hostsApi } from "./api";
import { HostCard } from "./HostCard";
import { HostTable } from "./HostTable";
import { WovenUpdateBulk } from "./WovenUpdateBulk";

export const hostsSearchSchema = listSearchSchema({
	sorts: ["name", "status", "last_seen_at", "created_at", "woven_version"],
	defaultSort: "name",
	filters: { status: z.enum(["online", "offline", "disabled"]) },
});

const VIEWS = ["table", "cards"] as const;

const VIEW_OPTIONS = [
	{ value: "cards", label: "Grid", icon: <MdGridView /> },
	{ value: "table", label: "Table", icon: <MdTableRows /> },
] as const;

function filterGroups(search: Record<string, unknown>): FilterGroup[] {
	return [
		{
			key: "status",
			label: "Status",
			value: typeof search.status === "string" ? search.status : undefined,
			options: [
				{ value: "online", label: "Online" },
				{ value: "offline", label: "Offline" },
				{ value: "disabled", label: "Disabled" },
			],
		},
	];
}

/** Hosts as a table or as cards with live CPU and memory. */
export function HostsPage() {
	const breadcrumbs = useBreadcrumbs();
	const controls = useListSearch(hostsSearchSchema);
	const { search } = controls;
	const [view, setView] = useStoredPreference("gw.hosts-view", VIEWS, "table");

	const query = useQuery({
		queryKey: listQueryKey(queryKeys.hosts.lists(), search),
		queryFn: () => hostsApi.list(search),
		placeholderData: keepPreviousData,
	});
	const counts = useQuery({ queryKey: queryKeys.hosts.serverCounts(), queryFn: () => hostsApi.serverCounts(), retry: false });
	const error = query.isError ? describeError(query.error) : null;
	const hosts = query.data?.items;
	const empty = (
		<GuideEmptyState
			guide="docs/user/hosts.md"
			title="No hosts"
			description="A host runs your game servers. Add one to get started."
			action={<AddHostDialog triggerVariant="outlined" />}
		/>
	);

	return (
		<PageLayout>
			<PageHeader
				title="Hosts"
				breadcrumbs={breadcrumbs}
				actions={
					<>
						<WovenUpdateBulk hosts={hosts ?? []} />
						<AddHostDialog />
					</>
				}
			/>
			<ListToolbar
				searchLabel="Search hosts"
				text={controls.text}
				onTextChange={controls.setText}
				filters={filterGroups(search)}
				onFilterChange={controls.setFilter}
				end={<SegmentedControl label="View" options={VIEW_OPTIONS} value={view} onChange={setView} />}
			/>
			{view === "table" ? (
				<HostTable
					serverCounts={counts.data}
					rows={hosts}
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
				<Card role="status" aria-label="Loading hosts">
					<Skeleton shape="block" />
				</Card>
			) : error ? (
				<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />
			) : hosts && hosts.length > 0 ? (
				<CardGrid aria-label="Hosts">
					{hosts.map((host) => (
						<HostCard key={host.id} host={host} serverCount={counts.data ? (counts.data.get(host.id) ?? 0) : undefined} />
					))}
				</CardGrid>
			) : controls.filtered ? (
				<EmptyState
					title="No matching hosts"
					description="No host matches the search or filters."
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
