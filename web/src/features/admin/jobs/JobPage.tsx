import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import { type DataColumn, DataTable, KeyValueList, Pagination } from "@/components/data";
import { Section } from "@/components/layout";
import { Badge, Button, EmptyState, ErrorState, Skeleton } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import { useConnectionState } from "@/lib/ws/useConnectionState";
import { ActionError } from "../ActionError";
import { AdminPage } from "../AdminPage";
import { jobName } from "../labels";
import { jobsApi, type RunView } from "./api";
import { durationOf, outcomeTone, startedBy } from "./format";
import { ScheduleDialog } from "./ScheduleDialog";
import { useJobList } from "./useJobList";
import { OFFLINE_POLL_MS } from "./useJobRun";

export const RUNS_PER_PAGE = 20;

const COLUMNS: DataColumn<RunView>[] = [
	{
		id: "started",
		header: "Started",
		primary: true,
		cell: (run) => (
			<Link to="/admin/jobs/runs/$runId" params={{ runId: run.id }}>
				{formatDateTime(run.started_at)}
			</Link>
		),
	},
	{ id: "result", header: "Result", cell: (run) => <Badge tone={outcomeTone(run.outcome)}>{run.outcome}</Badge> },
	{ id: "duration", header: "Time taken", cell: (run) => durationOf(run) },
	{ id: "by", header: "Started by", cell: (run) => startedBy(run) },
	{ id: "message", header: "Message", cell: (run) => run.message },
];

/** One job: what it does, when it runs and how its runs went. */
export function JobPage({ name }: { name: string }) {
	const navigate = useNavigate();
	const client = useQueryClient();
	const [page, setPage] = useState(1);
	const list = useJobList();
	const job = list.data?.find((entry) => entry.name === name);
	const offline = useConnectionState().kind !== "live";
	const runs = useQuery({
		queryKey: queryKeys.admin.jobRuns(name, page),
		queryFn: () => jobsApi.runs(name, page, RUNS_PER_PAGE),
		enabled: job !== undefined,
		retry: false,
		staleTime: 0,
		// A run that has just ended still reads as running here until the history is read once more
		refetchInterval: ({ state }) => (offline && (job?.running || state.data?.items.some((entry) => entry.outcome === "running")) ? OFFLINE_POLL_MS : false),
	});
	const run = useMutation({
		mutationFn: () => jobsApi.run(name),
		onSuccess: (runId) => void navigate({ to: "/admin/jobs/runs/$runId", params: { runId } }),
		onSettled: () => void client.invalidateQueries({ queryKey: queryKeys.admin.jobs() }),
	});
	const back = (
		<Button asChild intent="neutral">
			<Link to="/admin/jobs">All jobs</Link>
		</Button>
	);

	if (!job) {
		const error = list.isError ? describeError(list.error) : null;
		return (
			<AdminPage title={jobName(name)} actions={back}>
				{list.isPending ? (
					<Skeleton shape="block" />
				) : error ? (
					<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void list.refetch()} />
				) : (
					<EmptyState title="No such job" description="No background job has this name" />
				)}
			</AdminPage>
		);
	}

	return (
		<AdminPage
			title={jobName(name)}
			description={job.description}
			meta={job.running ? <Badge tone="info">Running</Badge> : null}
			actions={
				<>
					{back}
					<ScheduleDialog job={job} onSaved={() => void list.refetch()} />
					<Button variant="filled" disabled={job.running} pending={run.isPending} onClick={() => run.mutate()}>
						Run now
					</Button>
				</>
			}
		>
			<ActionError error={run.error} />
			<Section title="Schedule">
				<KeyValueList
					items={[
						{ label: "Runs", value: <code>{job.schedule}</code> },
						{ label: "Next run", value: job.enabled && job.next_run ? formatDateTime(job.next_run) : "Not scheduled" },
						{ label: "Enabled", value: job.enabled ? "Yes" : "No" },
						{ label: "Job", value: <code>{job.name}</code> },
					]}
				/>
			</Section>
			<Section title="Run history" flush>
				<DataTable
					label="Runs"
					columns={COLUMNS}
					rows={runs.data?.items}
					rowKey={(entry) => entry.id}
					loading={runs.isPending}
					fetching={runs.isFetching}
					error={runs.isError ? describeError(runs.error) : null}
					onRetry={() => void runs.refetch()}
					empty={<EmptyState title="No runs" description="This job has not run, or its history was removed" />}
					viewKey={String(page)}
				/>
				{runs.data && runs.data.total > RUNS_PER_PAGE ? (
					<Pagination page={page} perPage={RUNS_PER_PAGE} total={runs.data.total} onPageChange={setPage} />
				) : null}
			</Section>
		</AdminPage>
	);
}
