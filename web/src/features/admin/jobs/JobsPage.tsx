import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { type SimpleColumn, SimpleTable } from "@/components/data";
import { PageFilterBar, usePageFilter } from "@/components/filter";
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
import { RunProgress } from "./RunProgress";
import { ScheduleDialog } from "./ScheduleDialog";
import { useJobList } from "./useJobList";

/** Background jobs: next run, progress or last outcome, run now, enable or disable and schedule override. */
export function JobsPage() {
	const queryClient = useQueryClient();
	const navigate = useNavigate();
	const filter = usePageFilter();
	const query = useJobList();
	const refresh = () => queryClient.invalidateQueries({ queryKey: queryKeys.admin.jobs() });
	const run = useMutation({
		mutationFn: (name: string) => jobsApi.run(name),
		onSuccess: (runId) => void navigate({ to: "/admin/jobs/runs/$runId", params: { runId } }),
		onSettled: refresh,
	});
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
					<Link to="/admin/jobs/$name" params={{ name: job.name }}>
						{jobName(job.name)}
					</Link>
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
					<div>
						<Badge tone={outcomeTone(job.last_run.outcome)}>{job.last_run.outcome}</Badge>{" "}
						<Link to="/admin/jobs/runs/$runId" params={{ runId: job.last_run.id }} className={classes.stamp}>
							{formatDateTime(job.last_run.started_at)}
						</Link>{" "}
						{job.last_run.finished_at ? <span className={classes.stamp}>({durationOf(job.last_run)})</span> : null}
						{job.last_run.outcome === "running" ? <RunProgress run={job.last_run} label={`Progress of ${jobName(job.name)}`} /> : null}
						{job.last_run.message ? (
							<Text as="div" tone="muted" size="sm">
								{job.last_run.message}
							</Text>
						) : null}
					</div>
				) : (
					"Never"
				),
		},
		{
			id: "enabled",
			header: "Enabled",
			cell: (job) => (
				<Switch
					label={`${jobName(job.name)} enabled`}
					hideLabel
					checked={job.enabled}
					onCheckedChange={(enabled) => toggle.mutate({ name: job.name, enabled })}
				/>
			),
		},
		{
			id: "actions",
			header: "Actions",
			hideHeader: true,
			align: "end",
			nowrap: true,
			cell: (job) => (
				<Stack direction="row" gap="sm">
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

	const jobs = (query.data ?? []).filter((job) => filter.matches([job.name, jobName(job.name), job.description]));
	const error = query.isError ? describeError(query.error) : null;
	return (
		<AdminPage title="Jobs">
			<ActionError error={run.error ?? toggle.error} />
			{query.isPending ? (
				<Skeleton shape="block" />
			) : error ? (
				<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />
			) : (
				<>
					<PageFilterBar filter={filter} label="Search jobs" />
					<span role="status" className="gw-sr-only">
						{filter.active ? `${jobs.length} ${jobs.length === 1 ? "job" : "jobs"} shown` : ""}
					</span>
					<SimpleTable
						caption="Jobs"
						columns={columns}
						rows={jobs}
						rowKey={(job) => job.name}
						empty={
							filter.active ? (
								<EmptyState title="No results" description="No job matches the search." />
							) : (
								<EmptyState title="No jobs" description="No background jobs are registered." />
							)
						}
					/>
				</>
			)}
		</AdminPage>
	);
}
