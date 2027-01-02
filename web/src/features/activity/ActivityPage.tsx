import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { z } from "zod";
import { type FilterGroup, ListToolbar, listQueryKey, listSearchSchema, Pagination, useListSearch } from "@/components/data";
import { PageHeader, PageLayout, RowList, Stack } from "@/components/layout";
import { Alert, Button, EmptyState, ErrorState, Skeleton, Switch, Text } from "@/components/ui";
import { ActivityProgress } from "@/features/servers/tabs/ActivityTab";
import { useBreadcrumbs } from "@/features/shell/Breadcrumbs";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { type ActivityRow, activityApi } from "./api";

const STATES = ["open", "succeeded", "failed", "canceled", "expired"] as const;
const PERIODS = ["24h", "168h"] as const;

export const activitySearchSchema = listSearchSchema({
	sorts: ["created_at", "updated_at"],
	defaultDir: "desc",
	filters: { state: z.enum(STATES), since: z.enum(PERIODS), lookups: z.enum(["shown"]) },
});

const STATE_LABEL: Record<(typeof STATES)[number], string> = {
	open: "Not finished",
	succeeded: "Succeeded",
	failed: "Failed",
	canceled: "Canceled",
	expired: "Expired",
};

const PERIOD_LABEL: Record<(typeof PERIODS)[number], string> = { "24h": "Last 24 hours", "168h": "Last 7 days" };

const OPEN_STATES = ["queued", "dispatched", "acked", "running"];
const OPEN_REFRESH_MS = 5_000;
const IDLE_REFRESH_MS = 30_000;

/** Links to the server, on its Activity tab, and to the host of one activity. */
function Where({ activity }: { activity: ActivityRow }) {
	return (
		<Stack direction="row" gap="sm">
			{activity.server_id ? (
				activity.server_name ? (
					<Link to="/servers/$serverId" params={{ serverId: activity.server_id }} search={{ tab: "activity" }}>
						{activity.server_name}
					</Link>
				) : (
					<Text as="span" tone="muted" size="sm">
						Server not available
					</Text>
				)
			) : null}
			{activity.host_name ? (
				<Link to="/hosts/$hostId" params={{ hostId: activity.host_id }}>
					{activity.host_name}
				</Link>
			) : null}
		</Stack>
	);
}

/** Activities of every server and host the caller can see, with the filters in the URL. */
export function ActivityPage() {
	const controls = useListSearch(activitySearchSchema);
	const { search } = controls;
	const breadcrumbs = useBreadcrumbs();
	const query = useQuery({
		queryKey: listQueryKey(queryKeys.activity.all(), search),
		queryFn: () => activityApi.list(search),
		placeholderData: keepPreviousData,
		refetchInterval: ({ state }) => (state.data?.items.some((item) => OPEN_STATES.includes(item.state)) ? OPEN_REFRESH_MS : IDLE_REFRESH_MS),
	});
	const failure = query.isError ? describeError(query.error) : null;
	// A later read that fails leaves the list of the last good one
	const error = query.isRefetchError ? null : failure;
	const rows = query.data?.items ?? [];

	const filters: FilterGroup[] = [
		{ key: "state", label: "State", value: search.state, options: STATES.map((value) => ({ value, label: STATE_LABEL[value] })) },
		{ key: "since", label: "Changed", value: search.since, options: PERIODS.map((value) => ({ value, label: PERIOD_LABEL[value] })) },
	];

	return (
		<PageLayout>
			<PageHeader title="Activity" breadcrumbs={breadcrumbs} />
			<ListToolbar
				searchLabel="Search activity"
				text={controls.text}
				onTextChange={controls.setText}
				filters={filters}
				onFilterChange={controls.setFilter}
				end={
					<Switch
						label="Show short lookups"
						checked={search.lookups === "shown"}
						onCheckedChange={(shown) => controls.setFilter("lookups", shown ? "shown" : undefined)}
					/>
				}
			/>
			{query.isRefetchError && failure ? (
				<Alert
					tone="warning"
					action={
						<Button intent="neutral" variant="text" onClick={() => void query.refetch()}>
							Retry
						</Button>
					}
				>
					The activity could not be refreshed and may be out of date: {failure.message}
				</Alert>
			) : null}
			{query.isPending ? (
				<div role="status" aria-label="Loading activity">
					<Skeleton shape="block" />
				</div>
			) : error ? (
				<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />
			) : rows.length > 0 ? (
				<RowList framed aria-label="Activity">
					{rows.map((activity) => (
						<ActivityProgress
							key={activity.id}
							activity={activity}
							context={<Where activity={activity} />}
							subject={activity.server_name ?? activity.host_name ?? undefined}
						/>
					))}
				</RowList>
			) : controls.filtered ? (
				<EmptyState
					title="No matching activity"
					description="No activity matches the search or filters"
					action={
						<Button intent="neutral" onClick={controls.clearFilters}>
							Clear filters
						</Button>
					}
				/>
			) : (
				<EmptyState title="No activity yet" description="Starting, stopping, installing and backing up servers show up here" />
			)}
			<Pagination page={search.page} perPage={search.per_page} total={query.data?.total ?? 0} onPageChange={controls.setPage} />
		</PageLayout>
	);
}
