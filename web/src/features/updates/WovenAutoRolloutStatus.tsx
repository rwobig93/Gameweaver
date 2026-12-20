import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { Badge, type BadgeTone, Button, ErrorState, Skeleton, useToast } from "@/components/ui";
import classes from "@/features/admin/Admin.module.css";
import { describeReason } from "@/features/hosts/wovenUpdate";
import { api, unwrap } from "@/lib/api/client";
import { describeError } from "@/lib/api/describeError";
import type { components } from "@/lib/api/gen/schema";

export type WovenAutoRollout = components["schemas"]["WovenAutoRolloutView"];

const QUERY_KEY = ["updates", "woven-auto-rollout"] as const;

const STATE_TONE: Record<string, BadgeTone> = {
	waiting: "info",
	running: "primary",
	paused: "warning",
	completed: "success",
	cancelled: "neutral",
	queued: "neutral",
	pushed: "primary",
	succeeded: "success",
	failed: "error",
	skipped: "neutral",
};

/** Calls behind the automatic Woven update section; resume and cancel trigger the MFA step-up prompt through the transport. */
export class WovenAutoRolloutApi {
	public async get(): Promise<WovenAutoRollout> {
		return unwrap(await api.GET("/api/v1/updates/woven-auto-rollout"));
	}

	public async resume(): Promise<void> {
		unwrap(await api.POST("/api/v1/updates/woven-auto-rollout/resume"));
	}

	public async cancel(): Promise<void> {
		unwrap(await api.POST("/api/v1/updates/woven-auto-rollout/cancel"));
	}
}

export const wovenAutoRolloutApi = new WovenAutoRolloutApi();

/** Admin > Updates section: automatic Woven updates after a server update, the current rollout and which hosts it would move. */
export function WovenAutoRolloutStatus() {
	const client = useQueryClient();
	const { toast } = useToast();
	const query = useQuery({ queryKey: QUERY_KEY, queryFn: () => wovenAutoRolloutApi.get(), retry: false, refetchInterval: 30_000 });
	const act = useMutation({
		mutationFn: (action: "resume" | "cancel") => (action === "resume" ? wovenAutoRolloutApi.resume() : wovenAutoRolloutApi.cancel()),
		onSuccess: (_, action) => {
			toast({ title: action === "resume" ? "Rollout resumed" : "Rollout cancelled", tone: "success" });
			void client.invalidateQueries({ queryKey: QUERY_KEY });
		},
		onError: (failure) => toast({ title: "The rollout did not change", description: describeError(failure).message, tone: "error" }),
	});
	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}
	const view = query.data;
	const rollout = view.rollout;
	const open = rollout && ["waiting", "running", "paused"].includes(rollout.state);
	const eligible = view.preview.filter((host) => host.eligible);
	const skipped = view.preview.filter((host) => !host.eligible);
	return (
		<section className={classes.section} aria-label="Automatic Woven updates">
			<div className={classes.row}>
				<strong>Automatic Woven updates</strong>
				<Badge tone={view.enabled ? "success" : "neutral"}>{view.enabled ? "on" : "off"}</Badge>
				{rollout ? (
					<Badge tone={STATE_TONE[rollout.state] ?? "neutral"}>
						Woven {rollout.version} rollout {rollout.state}
					</Badge>
				) : null}
			</div>
			<p>
				With <code>updates.woven_auto_update</code> on in{" "}
				<Link to="/admin/settings" hash="settings-updates">
					settings
				</Link>
				, a confirmed server update is followed by Woven {view.version} on hosts: {view.settle_delay_secs / 60} minutes after the server started on it,
				one canary host, then up to {view.batch_size} hosts at a time. A failure pauses the rollout.
			</p>
			{view.source === "release" ? <p className={classes.warning}>Hosts follow the latest release, so automatic updates have no effect.</p> : null}
			{rollout?.pause_reason ? <p className={rollout.state === "paused" ? classes.alert : classes.hint}>{rollout.pause_reason}</p> : null}
			{rollout?.state === "waiting" ? <p className={classes.hint}>Waiting until {new Date(rollout.settle_until).toLocaleString()}.</p> : null}
			{open ? (
				<div className={classes.actions}>
					{rollout.state === "paused" ? (
						<Button variant="filled" pending={act.isPending} onClick={() => act.mutate("resume")}>
							Resume rollout
						</Button>
					) : null}
					<Button intent="error" pending={act.isPending} onClick={() => act.mutate("cancel")}>
						Cancel rollout
					</Button>
				</div>
			) : null}
			{rollout && rollout.hosts.length > 0 ? (
				<table className={classes.diff}>
					<thead>
						<tr>
							<th scope="col">Host</th>
							<th scope="col">State</th>
							<th scope="col">Batch</th>
							<th scope="col">Detail</th>
						</tr>
					</thead>
					<tbody>
						{rollout.hosts.map((host) => (
							<tr key={host.host_id}>
								<td>{host.name || host.host_id}</td>
								<td>
									<Badge tone={STATE_TONE[host.state] ?? "neutral"}>{host.state}</Badge>
								</td>
								<td>{host.batch ?? "-"}</td>
								<td>{host.reason ? describeReason(host.reason) : host.attempts > 1 ? `attempt ${host.attempts}` : ""}</td>
							</tr>
						))}
					</tbody>
				</table>
			) : null}
			{!open ? (
				<details>
					<summary>
						A rollout of Woven {view.version} would update {eligible.length} {eligible.length === 1 ? "host" : "hosts"}
					</summary>
					<ul className={classes.stack}>
						{eligible.map((host) => (
							<li key={host.host_id}>
								{host.name}
								{host.online ? null : <span className={classes.muted}> (when it connects)</span>}
							</li>
						))}
						{skipped.map((host) => (
							<li key={host.host_id} className={classes.muted}>
								{host.name}: skipped, {describeReason(host.reason)}
							</li>
						))}
					</ul>
				</details>
			) : null}
		</section>
	);
}
