import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useState } from "react";
import { type KeyValueItem, KeyValueList } from "@/components/data";
import { Section } from "@/components/layout";
import { Alert, AlertDialog, Badge, Button, EmptyState, ErrorState, Skeleton } from "@/components/ui";
import { useCan } from "@/features/shell/useCan";
import { describeError } from "@/lib/api/describeError";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import { ActionError } from "../ActionError";
import { AdminPage } from "../AdminPage";
import { jobName } from "../labels";
import { jobsApi, type RunView } from "./api";
import { announcement, durationOf, outcomeTone, startedBy } from "./format";
import { RunLogView } from "./RunLogView";
import { RunProgress } from "./RunProgress";
import { useJobRun } from "./useJobRun";

function isGone(error: unknown): boolean {
	return error instanceof ApiError && error.status === 404;
}

/** One run of a job: live progress, result, counters and log, and Cancel for those who may. */
export function JobRunPage({ runId }: { runId: string }) {
	const { query, log, connection } = useJobRun(runId);
	const client = useQueryClient();
	const can = useCan();
	const manages = can("jobs.manage");
	const [confirming, setConfirming] = useState(false);
	const cancel = useMutation({
		mutationFn: () => jobsApi.cancel(runId),
		onSettled: () => {
			setConfirming(false);
			void query.refetch();
			void client.invalidateQueries({ queryKey: queryKeys.admin.jobs(), exact: true });
		},
	});

	const run = query.data;
	if (!run) {
		const error = query.isError ? describeError(query.error) : null;
		return (
			<AdminPage title="Job run">
				{!error ? (
					<Skeleton shape="block" />
				) : isGone(query.error) ? (
					<EmptyState title="Run not found" description="It does not exist, or it was removed with the old run history." />
				) : (
					<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />
				)}
			</AdminPage>
		);
	}

	const running = run.outcome === "running";
	const removed = isGone(query.error);
	const name = jobName(run.job);
	return (
		<AdminPage
			title={`${name} run`}
			meta={<Badge tone={outcomeTone(run.outcome)}>{run.outcome}</Badge>}
			actions={
				<>
					{manages ? (
						<Button asChild intent="neutral">
							<Link to="/admin/jobs/$name" params={{ name: run.job }}>
								All runs
							</Link>
						</Button>
					) : null}
					{manages && running && !removed ? (
						<AlertDialog
							open={confirming}
							onOpenChange={setConfirming}
							trigger={<Button intent="error">Cancel run</Button>}
							title={`Cancel this ${name} run?`}
							description="The job is asked to stop and is ended if it does not. What it already did stays."
							cancelLabel="Keep running"
							actionLabel="Cancel run"
							actionIntent="error"
							actionPending={cancel.isPending}
							onAction={() => cancel.mutate()}
						/>
					) : null}
				</>
			}
		>
			<ActionError error={cancel.error} />
			{removed ? <Alert tone="warning">This run was removed. What you see was loaded before</Alert> : null}
			{running && !removed && connection.kind !== "live" ? <Alert tone="warning">Live updates are interrupted, so this page may be behind</Alert> : null}
			{running ? null : <Result run={run} />}
			<span role="status" className="gw-sr-only">
				{announcement(run)}
			</span>
			{running ? (
				<Section title="Progress">
					<RunProgress run={run} label={`Progress of ${name}`} />
					{run.message ? <p>{run.message}</p> : null}
				</Section>
			) : null}
			<Section title="Details">
				<KeyValueList items={facts(run)} />
			</Section>
			{Object.keys(run.counters).length > 0 ? (
				<Section title="Counts">
					<KeyValueList items={Object.entries(run.counters).map(([key, value]) => ({ label: key.replaceAll("_", " "), value }))} />
				</Section>
			) : null}
			<Section title="Log">
				<RunLogView job={run.job} log={log} dropped={run.log_dropped} running={running} />
			</Section>
		</AdminPage>
	);
}

function Result({ run }: { run: RunView }) {
	const tone = outcomeTone(run.outcome);
	return (
		<Alert tone={tone} title={run.outcome === "success" ? "Finished" : `Ended: ${run.outcome}`}>
			{run.message || "The job reported nothing"}
		</Alert>
	);
}

function facts(run: RunView): KeyValueItem[] {
	return [
		{ label: "Started", value: formatDateTime(run.started_at) },
		{ label: "Started by", value: startedBy(run) },
		...(run.finished_at
			? [
					{ label: "Ended", value: formatDateTime(run.finished_at) },
					{ label: "Time taken", value: durationOf(run) },
				]
			: []),
	];
}
