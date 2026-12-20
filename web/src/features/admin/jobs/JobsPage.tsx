import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Badge, Button, EmptyState, ErrorState, Skeleton, Switch } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
import { jobsApi } from "./api";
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

	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}
	return (
		<div className={classes.page}>
			<h1>Jobs</h1>
			<ActionError error={run.error ?? toggle.error} />
			{query.data.length === 0 ? (
				<EmptyState title="No jobs" description="No background jobs are registered." />
			) : (
				<ul className={classes.stack} aria-label="Jobs">
					{query.data.map((job) => (
						<li key={job.name} className={classes.section} aria-label={job.name}>
							<div className={classes.row}>
								<strong>{job.name}</strong>
								<span className={classes.actions}>
									<Button
										variant="filled"
										aria-label={`${job.running ? "Running" : "Run now"} for ${job.name}`}
										disabled={job.running}
										pending={run.isPending && run.variables === job.name}
										onClick={() => run.mutate(job.name)}
									>
										{job.running ? "Running" : "Run now"}
									</Button>
									<ScheduleDialog job={job} onSaved={() => void refresh()} />
								</span>
							</div>
							<p className={classes.hint}>{job.description}</p>
							<Switch
								label={`${job.name} enabled`}
								checked={job.enabled}
								onCheckedChange={(enabled) => toggle.mutate({ name: job.name, enabled })}
							/>
							<dl>
								<dt>Schedule</dt>
								<dd>
									<code>{job.schedule}</code> {job.overridden ? <Badge tone="info">Overridden</Badge> : null}
								</dd>
								<dt>Next run</dt>
								<dd>{job.enabled && job.next_run ? formatDateTime(job.next_run) : "Not scheduled"}</dd>
								<dt>Last run</dt>
								<dd>
									{job.last_run ? (
										<>
											<Badge tone={outcomeTone(job.last_run.outcome)}>{job.last_run.outcome}</Badge>{" "}
											{formatDateTime(job.last_run.started_at)} ({durationOf(job.last_run)})
											{job.last_run.message ? <span className={classes.muted}> - {job.last_run.message}</span> : null}
										</>
									) : (
										"Never"
									)}
								</dd>
							</dl>
						</li>
					))}
				</ul>
			)}
		</div>
	);
}
