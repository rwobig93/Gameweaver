import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type ReactNode, useState } from "react";
import { RowList, RowListItem, Section, Stack } from "@/components/layout";
import { Badge, type BadgeTone, Button, EmptyState, ErrorState, ProgressBar, Skeleton, Text } from "@/components/ui";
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
	canceled: "warning",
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

export interface ActivityProgressProps {
	activity: Activity;
	/** Where the activity runs, for a list that spans servers and hosts. */
	context?: ReactNode;
	/** Name of that server or host, to tell the Cancel buttons of such a list apart. */
	subject?: string | undefined;
}

/** One activity: state, the phases it went through, a progress bar and the latest message. */
export function ActivityProgress({ activity, context, subject }: ActivityProgressProps) {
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
		onSuccess: () => {
			void client.invalidateQueries({ queryKey: queryKeys.servers.activity(activity.server_id ?? "") });
			void client.invalidateQueries({ queryKey: queryKeys.activity.all() });
		},
		onError: (error) => fail("Could not cancel", error),
	});
	const active = ACTIVE.includes(activity.state);
	const earlier = seen.filter((item) => item !== phase);
	const titleId = `activity-${activity.id}`;

	return (
		<RowListItem
			aria-labelledby={titleId}
			status={<Badge tone={STATE_TONE[activity.state] ?? "neutral"}>{kindLabel(activity.state)}</Badge>}
			actions={
				active && activity.cancelable ? (
					<Button
						intent="neutral"
						pending={cancel.isPending}
						onClick={() => cancel.mutate()}
						aria-label={`Cancel ${kindLabel(activity.kind)}${subject ? ` of ${subject}` : ""}`}
					>
						Cancel
					</Button>
				) : null
			}
		>
			<Stack direction="row" gap="sm">
				<strong id={titleId}>{kindLabel(activity.kind)}</strong>
				<Text as="span" tone="muted" size="sm">
					{formatDateTime(activity.created_at)}
				</Text>
			</Stack>
			{context}
			{active ? (
				<>
					<ol className={classes.phases} aria-label="Phases">
						{earlier.map((item) => (
							<li key={item}>{phaseLabel(item)} (done)</li>
						))}
						{phase ? <li aria-current="step">{phaseLabel(phase)}</li> : <li aria-current="step">Waiting for the host</li>}
					</ol>
					<ProgressBar
						label={`${kindLabel(activity.kind)} progress`}
						{...(activity.percent !== null && activity.percent !== undefined ? { value: activity.percent } : {})}
					/>
					<span className="gw-sr-only" role="status" aria-live="polite">
						{phase ? `${kindLabel(activity.kind)}: ${phaseLabel(phase)}` : ""}
					</span>
				</>
			) : null}
			{active && phase === STEAM_GUARD_PHASE ? <SteamGuardPrompt activityId={activity.id} serverId={activity.server_id ?? ""} /> : null}
			{activity.message ? <Text tone="muted">{activity.message}</Text> : null}
			{activity.state === "failed" && activity.error_code ? (
				<Text tone="error" role="alert">
					Failed: {activity.error_code}
				</Text>
			) : null}
		</RowListItem>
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
		<Section title="Recent activity">
			<Text tone="muted" size="sm">
				Finished commands are removed after the retention period an administrator sets (30 days by default), so this list only goes back that far.
			</Text>
			{items.length === 0 ? (
				<EmptyState level={3} title="No activity yet" description="Starting, stopping, installing and backing up this server show up here." />
			) : (
				<RowList aria-label="Activity">
					{items.map((activity) => (
						<ActivityProgress key={activity.id} activity={activity} />
					))}
				</RowList>
			)}
		</Section>
	);
}
