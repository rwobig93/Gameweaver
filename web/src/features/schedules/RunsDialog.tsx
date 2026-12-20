import { useQuery } from "@tanstack/react-query";
import { type ReactNode, useState } from "react";
import { Badge, type BadgeTone, Button, Dialog, DialogClose, EmptyState, ErrorState, Skeleton } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import { schedulesApi } from "./api";
import classes from "./Schedules.module.css";

/** Badge colours of the run outcomes. */
export const OUTCOME_TONE: Record<string, BadgeTone> = { running: "info", succeeded: "success", failed: "error", skipped: "warning", missed: "warning" };

function Runs({ serverId, scheduleId }: { serverId: string; scheduleId: string }) {
	const query = useQuery({ queryKey: queryKeys.schedules.runs(serverId, scheduleId), queryFn: () => schedulesApi.runs(serverId, scheduleId) });
	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		return <ErrorState message={describeError(query.error).message} onRetry={() => void query.refetch()} retryPending={query.isFetching} />;
	}
	if (query.data.length === 0) {
		return <EmptyState title="No runs yet" description="Runs appear here when the schedule fires." />;
	}
	return (
		<div className={classes.tableWrap}>
			<table className={classes.table}>
				<caption className="gw-sr-only">Runs of the schedule, newest first</caption>
				<thead>
					<tr>
						<th scope="col">Due</th>
						<th scope="col">Outcome</th>
						<th scope="col">Details</th>
					</tr>
				</thead>
				<tbody>
					{query.data.map((run) => (
						<tr key={run.id}>
							<th scope="row">{formatDateTime(run.scheduled_for)}</th>
							<td>
								<Badge tone={OUTCOME_TONE[run.outcome] ?? "neutral"}>{run.outcome}</Badge>
							</td>
							<td>{run.message}</td>
						</tr>
					))}
				</tbody>
			</table>
		</div>
	);
}

/** The last runs of a schedule. */
export function RunsDialog({ serverId, scheduleId, name, trigger }: { serverId: string; scheduleId: string; name: string; trigger: ReactNode }) {
	const [open, setOpen] = useState(false);
	return (
		<Dialog
			open={open}
			onOpenChange={setOpen}
			title={`Runs of ${name}`}
			description="The last 50 runs, newest first."
			trigger={trigger}
			footer={
				<DialogClose asChild>
					<Button intent="secondary">Close</Button>
				</DialogClose>
			}
		>
			{open ? <Runs serverId={serverId} scheduleId={scheduleId} /> : null}
		</Dialog>
	);
}
