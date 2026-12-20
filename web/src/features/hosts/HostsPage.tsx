import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { MdGridView, MdTableRows } from "react-icons/md";
import { z } from "zod";
import { type FilterGroup, ListToolbar, listQueryKey, listSearchSchema, Pagination, useListSearch } from "@/components/data";
import { Button, EmptyState, ErrorState, Skeleton } from "@/components/ui";
import { useStoredPreference } from "@/features/games/useStoredPreference";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { AddHostDialog } from "./AddHostDialog";
import { hostsApi } from "./api";
import { HostCard } from "./HostCard";
import classes from "./Hosts.module.css";
import { HostTable } from "./HostTable";
import { WovenUpdateBulk } from "./WovenUpdateBulk";

export const hostsSearchSchema = listSearchSchema({
	sorts: ["name", "status", "last_seen_at", "created_at", "woven_version"],
	defaultSort: "name",
	filters: { status: z.enum(["online", "offline", "disabled"]) },
});

const VIEWS = ["table", "cards"] as const;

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
	const empty = <EmptyState title="No hosts" description="A host runs your game servers. Add one to get started." action={<AddHostDialog />} />;

	return (
		<>
			<div className={classes.heading}>
				<h1>Hosts</h1>
				<WovenUpdateBulk hosts={hosts ?? []} />
				<AddHostDialog />
			</div>
			<ListToolbar
				searchLabel="Search hosts"
				text={controls.text}
				onTextChange={controls.setText}
				filters={filterGroups(search)}
				onFilterChange={controls.setFilter}
			/>
			<div className={classes.controls}>
				<Button
					intent={view === "table" ? "primary" : "secondary"}
					aria-pressed={view === "table"}
					startIcon={<MdTableRows aria-hidden="true" />}
					onClick={() => setView("table")}
				>
					Table
				</Button>
				<Button
					intent={view === "cards" ? "primary" : "secondary"}
					aria-pressed={view === "cards"}
					startIcon={<MdGridView aria-hidden="true" />}
					onClick={() => setView("cards")}
				>
					Cards
				</Button>
			</div>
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
				<div role="status" aria-label="Loading hosts">
					<Skeleton shape="block" />
				</div>
			) : error ? (
				<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />
			) : hosts && hosts.length > 0 ? (
				<ul className={classes.cards}>
					{hosts.map((host) => (
						<HostCard key={host.id} host={host} serverCount={counts.data ? (counts.data.get(host.id) ?? 0) : undefined} />
					))}
				</ul>
			) : controls.filtered ? (
				<EmptyState
					title="No matching hosts"
					description="No host matches the search or filters."
					action={<Button onClick={controls.clearFilters}>Clear filters</Button>}
				/>
			) : (
				empty
			)}
			<Pagination page={search.page} perPage={search.per_page} total={query.data?.total ?? 0} onPageChange={controls.setPage} />
		</>
	);
}
