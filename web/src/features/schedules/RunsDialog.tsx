import { useQuery } from "@tanstack/react-query";
import { type ReactNode, useState } from "react";
import { SimpleTable } from "@/components/data";
import { Badge, type BadgeTone, Button, Dialog, DialogClose, EmptyState, ErrorState, Skeleton } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import { schedulesApi } from "./api";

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
	return (
		<SimpleTable
			caption="Runs of the schedule, newest first"
			rows={query.data}
			rowKey={(run) => run.id}
			empty={<EmptyState level={3} title="No runs yet" description="Runs appear here when the schedule fires." />}
			columns={[
				{ id: "due", header: "Due", primary: true, cell: (run) => formatDateTime(run.scheduled_for) },
				{ id: "outcome", header: "Outcome", cell: (run) => <Badge tone={OUTCOME_TONE[run.outcome] ?? "neutral"}>{run.outcome}</Badge> },
				{ id: "details", header: "Details", cell: (run) => run.message },
			]}
		/>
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
					<Button intent="neutral">Close</Button>
				</DialogClose>
			}
		>
			{open ? <Runs serverId={serverId} scheduleId={scheduleId} /> : null}
		</Dialog>
	);
}
