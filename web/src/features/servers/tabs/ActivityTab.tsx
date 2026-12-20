import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Badge, type BadgeTone, Button, EmptyState, ErrorState, Skeleton } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import { type Activity, serversApi } from "../api";
import { useFailureToast } from "../notify";
import classes from "../Servers.module.css";
import { STEAM_GUARD_PHASE, SteamGuardPrompt } from "./SteamGuardPrompt";

const ACTIVE = ["queued", "dispatched", "acked", "running"];

const STATE_TONE: Record<string, BadgeTone> = {
	queued: "neutral",
	dispatched: "info",
	acked: "info",
	running: "info",
	succeeded: "success",
	failed: "error",
	cancelled: "warning",
	expired: "warning",
};

/** "server_install" as "Server install". */
export function kindLabel(kind: string): string {
	const text = kind.replaceAll("_", " ");
	return text.charAt(0).toUpperCase() + text.slice(1);
}

function phaseLabel(phase: string): string {
	return kindLabel(phase);
}

/** One activity: state, the phases it went through, a progress bar and the latest message. */
export function ActivityProgress({ activity }: { activity: Activity }) {
	const client = useQueryClient();
	const fail = useFailureToast();
	const phase = activity.phase ?? null;
	const [track, setTrack] = useState<{ phase: string | null; seen: string[] }>({ phase: null, seen: [] });
	if (phase && phase !== track.phase) {
		setTrack({ phase, seen: track.seen.includes(phase) ? track.seen : [...track.seen, phase] });
	}
	const seen = track.seen;
	const cancel = useMutation({
		mutationFn: () => serversApi.cancelActivity(activity.id),
		onSuccess: () => void client.invalidateQueries({ queryKey: queryKeys.servers.activity(activity.server_id ?? "") }),
		onError: (error) => fail("Could not cancel", error),
	});
	const active = ACTIVE.includes(activity.state);
	const earlier = seen.filter((item) => item !== phase);
	const titleId = `activity-${activity.id}`;

	return (
		<li className={classes.activity} aria-labelledby={titleId}>
			<div className={classes.row}>
				<strong id={titleId}>{kindLabel(activity.kind)}</strong>
				<Badge tone={STATE_TONE[activity.state] ?? "neutral"}>{activity.state}</Badge>
				<span className={classes.muted}>{formatDateTime(activity.created_at)}</span>
				{active && activity.cancellable ? (
					<Button intent="secondary" pending={cancel.isPending} onClick={() => cancel.mutate()} aria-label={`Cancel ${kindLabel(activity.kind)}`}>
						Cancel
					</Button>
				) : null}
			</div>
			{active ? (
				<>
					<ol className={classes.phases} aria-label="Phases">
						{earlier.map((item) => (
							<li key={item}>{phaseLabel(item)} (done)</li>
						))}
						{phase ? <li aria-current="step">{phaseLabel(phase)}</li> : <li aria-current="step">Waiting for the host</li>}
					</ol>
					<progress
						aria-label={`${kindLabel(activity.kind)} progress`}
						max={100}
						{...(activity.percent !== null && activity.percent !== undefined ? { value: activity.percent } : {})}
					/>
					<span className="gw-sr-only" role="status" aria-live="polite">
						{phase ? `${kindLabel(activity.kind)}: ${phaseLabel(phase)}` : ""}
					</span>
				</>
			) : null}
			{active && phase === STEAM_GUARD_PHASE ? <SteamGuardPrompt activityId={activity.id} serverId={activity.server_id ?? ""} /> : null}
			{activity.message ? <p className={classes.muted}>{activity.message}</p> : null}
			{activity.state === "failed" && activity.error_code ? <p role="alert">Failed: {activity.error_code}</p> : null}
		</li>
	);
}

/** Commands for this server with live progress; finished ones are removed after the retention period. */
export function ActivityTab({ serverId }: { serverId: string }) {
	const query = useQuery({ queryKey: queryKeys.servers.activity(serverId), queryFn: () => serversApi.activity(serverId) });
	if (query.isPending) {
		return (
			<div role="status" aria-label="Loading activity">
				<Skeleton shape="block" />
			</div>
		);
	}
	if (query.isError) {
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}
	const items = query.data.items;
	return (
		<div className={classes.stack}>
			<p className={classes.muted}>
				Finished commands are removed after the retention period an administrator sets (30 days by default), so this list only goes back that far.
			</p>
			{items.length === 0 ? (
				<EmptyState title="No activity yet" description="Starting, stopping, installing and backing up this server show up here." />
			) : (
				<ul className={classes.list} aria-label="Activity">
					{items.map((activity) => (
						<ActivityProgress key={activity.id} activity={activity} />
					))}
				</ul>
			)}
		</div>
	);
}
