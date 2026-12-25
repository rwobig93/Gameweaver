import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type SimpleColumn, SimpleTable } from "@/components/data";
import { Stack } from "@/components/layout";
import { Badge, Button, EmptyState, ErrorState, Skeleton, Switch, Text } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
import { AdminPage } from "../AdminPage";
import { jobName } from "../labels";
import { type JobView, jobsApi } from "./api";
import { durationOf, outcomeTone } from "./format";
import { ScheduleDialog } from "./ScheduleDialog";

/** Polling interval while a run is in progress; stops as soon as nothing runs. */
export const RUNNING_POLL_MS = 2000;

/** Background jobs: next run, last outcome and duration, run now, enable or disable and schedule override. */
export function JobsPage() {
	const queryClient = useQueryClient();
	const query = useQuery({
		queryKey: queryKeys.admin.jobs(),
		queryFn: () => jobsApi.list(),
		retry: false,
		staleTime: 0,
		refetchInterval: (state) => (state.state.data?.some((job) => job.running) ? RUNNING_POLL_MS : false),
	});
	const refresh = () => queryClient.invalidateQueries({ queryKey: queryKeys.admin.jobs() });
	const run = useMutation({ mutationFn: (name: string) => jobsApi.run(name), onSettled: refresh });
	const toggle = useMutation({
		mutationFn: ({ name, enabled }: { name: string; enabled: boolean }) => jobsApi.setEnabled(name, enabled),
		onSettled: refresh,
	});

	const columns: SimpleColumn<JobView>[] = [
		{
			id: "job",
			header: "Job",
			primary: true,
			cell: (job) => (
				<>
					{jobName(job.name)}
					<Text as="span" tone="muted" size="sm" className={classes.key}>
						{job.name}
					</Text>
					<Text as="div" tone="muted" size="sm" className={classes.detail}>
						{job.description}
					</Text>
				</>
			),
		},
		{
			id: "schedule",
			header: "Schedule",
			cell: (job) => (
				<>
					<code>{job.schedule}</code> {job.overridden ? <Badge tone="info">Overridden</Badge> : null}
				</>
			),
		},
		{ id: "next", header: "Next run", cell: (job) => (job.enabled && job.next_run ? formatDateTime(job.next_run) : "Not scheduled") },
		{
			id: "last",
			header: "Last run",
			cell: (job) =>
				job.last_run ? (
					<>
						<Badge tone={outcomeTone(job.last_run.outcome)}>{job.last_run.outcome}</Badge> {formatDateTime(job.last_run.started_at)} (
						{durationOf(job.last_run)})
						{job.last_run.message ? (
							<Text as="div" tone="muted" size="sm">
								{job.last_run.message}
							</Text>
						) : null}
					</>
				) : (
					"Never"
				),
		},
		{
			id: "enabled",
			header: "Enabled",
			cell: (job) => (
				<span className={classes.switchOnly}>
					<Switch
						label={`${jobName(job.name)} enabled`}
						checked={job.enabled}
						onCheckedChange={(enabled) => toggle.mutate({ name: job.name, enabled })}
					/>
				</span>
			),
		},
		{
			id: "actions",
			header: "Actions",
			hideHeader: true,
			align: "end",
			cell: (job) => (
				<Stack direction="row" gap="sm" className={classes.nowrap}>
					<Button
						intent="neutral"
						aria-label={`${job.running ? "Running" : "Run now"} for ${jobName(job.name)}`}
						disabled={job.running}
						pending={run.isPending && run.variables === job.name}
						onClick={() => run.mutate(job.name)}
					>
						{job.running ? "Running" : "Run now"}
					</Button>
					<ScheduleDialog job={job} onSaved={() => void refresh()} />
				</Stack>
			),
		},
	];

	const error = query.isError ? describeError(query.error) : null;
	return (
		<AdminPage title="Jobs">
			<ActionError error={run.error ?? toggle.error} />
			{query.isPending ? (
				<Skeleton shape="block" />
			) : error ? (
				<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />
			) : (
				<SimpleTable
					caption="Jobs"
					columns={columns}
					rows={query.data ?? []}
					rowKey={(job) => job.name}
					empty={<EmptyState title="No jobs" description="No background jobs are registered." />}
				/>
			)}
		</AdminPage>
	);
}
