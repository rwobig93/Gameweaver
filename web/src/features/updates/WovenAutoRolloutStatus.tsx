import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { SimpleTable } from "@/components/data";
import { CollapsibleSection } from "@/components/filter";
import { Alert, Badge, type BadgeTone, Button, ErrorState, Skeleton, Text, useToast } from "@/components/ui";
import { describeReason } from "@/features/hosts/wovenUpdate";
import { api, unwrap } from "@/lib/api/client";
import { describeError } from "@/lib/api/describeError";
import type { components } from "@/lib/api/gen/schema";
import { formatDateTime } from "@/lib/format/dateTime";

export type WovenAutoRollout = components["schemas"]["WovenAutoRolloutView"];

const QUERY_KEY = ["updates", "woven-auto-rollout"] as const;

const STATE_TONE: Record<string, BadgeTone> = {
	waiting: "info",
	running: "primary",
	paused: "warning",
	completed: "success",
	canceled: "neutral",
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
			toast({ title: action === "resume" ? "Rollout resumed" : "Rollout canceled", tone: "success" });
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
		<CollapsibleSection
			id="updates-rollout"
			searchContent
			pinned={rollout?.state === "paused"}
			error={act.isError}
			title="Automatic Woven updates"
			actions={<Badge tone={view.enabled ? "success" : "neutral"}>{view.enabled ? "on" : "off"}</Badge>}
			footer={
				open ? (
					<>
						<Button intent="error" pending={act.isPending} onClick={() => act.mutate("cancel")}>
							Cancel rollout
						</Button>
						{rollout.state === "paused" ? (
							<Button variant="filled" pending={act.isPending} onClick={() => act.mutate("resume")}>
								Resume rollout
							</Button>
						) : null}
					</>
				) : null
			}
		>
			{rollout ? (
				<div>
					<Badge tone={STATE_TONE[rollout.state] ?? "neutral"}>
						Woven {rollout.version} rollout {rollout.state}
					</Badge>
				</div>
			) : null}
			<Text>
				With automatic Woven updates (<code>updates.woven_auto_update</code>) on in{" "}
				<Link to="/admin/settings" hash="settings-updates">
					settings
				</Link>
				, a confirmed server update is followed by Woven {view.version} on hosts: {view.settle_delay_secs / 60} minutes after the server started on it,
				one canary host, then up to {view.batch_size} hosts at a time. A failure pauses the rollout.
			</Text>
			{view.source === "release" ? (
				<Alert tone="warning" role="note">
					Hosts follow the latest release, so automatic updates have no effect.
				</Alert>
			) : null}
			{rollout?.pause_reason ? (
				<Alert tone={rollout.state === "paused" ? "error" : "info"} role="note">
					{rollout.pause_reason}
				</Alert>
			) : null}
			{rollout?.state === "waiting" ? (
				<Text tone="muted" size="sm">
					Waiting until {formatDateTime(rollout.settle_until)}.
				</Text>
			) : null}
			{rollout && rollout.hosts.length > 0 ? (
				<SimpleTable
					caption="Rollout hosts"
					columns={[
						{ id: "host", header: "Host", primary: true, cell: (host) => host.name || host.host_id },
						{ id: "state", header: "State", cell: (host) => <Badge tone={STATE_TONE[host.state] ?? "neutral"}>{host.state}</Badge> },
						{ id: "batch", header: "Batch", cell: (host) => host.batch ?? "-" },
						{
							id: "detail",
							header: "Detail",
							cell: (host) => (host.reason ? describeReason(host.reason) : host.attempts > 1 ? `attempt ${host.attempts}` : ""),
						},
					]}
					rows={rollout.hosts}
					rowKey={(host) => host.host_id}
				/>
			) : null}
			{!open ? (
				<details>
					<summary>
						A rollout of Woven {view.version} would update {eligible.length} {eligible.length === 1 ? "host" : "hosts"}
					</summary>
					<ul>
						{eligible.map((host) => (
							<li key={host.host_id}>
								{host.name}
								{host.online ? null : (
									<Text as="span" tone="muted">
										{" "}
										(when it connects)
									</Text>
								)}
							</li>
						))}
						{skipped.map((host) => (
							<li key={host.host_id}>
								<Text as="span" tone="muted">
									{host.name}: skipped, {describeReason(host.reason)}
								</Text>
							</li>
						))}
					</ul>
				</details>
			) : null}
		</CollapsibleSection>
	);
}
