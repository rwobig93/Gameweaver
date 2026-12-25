import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { MdSystemUpdateAlt } from "react-icons/md";
import { Alert, AlertDialog, Badge, Button, ProgressBar, Switch, Text, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { HOST_VERBS, useHostAccess } from "./access";
import type { HostDetail } from "./api";
import classes from "./Hosts.module.css";
import { ReleaseNotesLink } from "./ReleaseNotesLink";
import { describeReason, describeSource, FINAL_STATES, wovenUpdateApi } from "./wovenUpdate";

const PHASES: Record<string, string> = {
	verifying: "Verifying the signed update",
	downloading: "Downloading",
	staging: "Waiting for running commands, then staging",
	restarting: "Restarting Woven",
};

/** Follows one Woven update until it ends; the server settles it when the host reconnects. */
function UpdateProgress({ hostId, activityId }: { hostId: string; activityId: string }) {
	const client = useQueryClient();
	const activity = useQuery({
		queryKey: [...queryKeys.hosts.detail(hostId), "woven-update", activityId],
		queryFn: async () => {
			const view = await wovenUpdateApi.activity(activityId);
			if (FINAL_STATES.has(view.state)) {
				void client.invalidateQueries({ queryKey: queryKeys.hosts.detail(hostId) });
			}
			return view;
		},
		refetchInterval: (query) => (query.state.data && FINAL_STATES.has(query.state.data.state) ? false : 2000),
	});
	const view = activity.data;
	if (!view) {
		return null;
	}
	if (view.state === "succeeded") {
		return <Badge tone="success">Woven updated</Badge>;
	}
	if (FINAL_STATES.has(view.state)) {
		return (
			<Text as="span" tone="error" role="status">
				Woven update {view.state}
				{view.message ? `: ${view.message}` : null}
			</Text>
		);
	}
	const label = view.phase ? (PHASES[view.phase] ?? view.phase) : "Queued";
	return (
		<span className={classes.progress} role="status">
			<span>{label}</span>
			<ProgressBar label="Woven update progress" {...(view.percent === null ? {} : { value: view.percent })} />
		</span>
	);
}

/** The host's Woven version against its update target, with the update action for `host.manage` holders. */
export function WovenUpdateAction({ host }: { host: HostDetail }) {
	const access = useHostAccess(host.id);
	const { toast } = useToast();
	const [open, setOpen] = useState(false);
	const [confirmFailed, setConfirmFailed] = useState(false);
	const [activityId, setActivityId] = useState<string | null>(null);
	const update = host.update;
	const target = update.version;

	const push = useMutation({
		mutationFn: () => wovenUpdateApi.push(host.id, target ?? "", confirmFailed),
		onSuccess: (queued) => {
			setActivityId(queued.command_id);
			setOpen(false);
			toast({ title: `Woven update to ${queued.version} queued`, tone: "success" });
		},
		onError: (failure) => toast({ title: "The update was not queued", description: describeError(failure).message, tone: "error" }),
	});

	if (activityId) {
		return <UpdateProgress hostId={host.id} activityId={activityId} />;
	}
	if (update.state === "up_to_date") {
		return <Badge tone="success">Woven up to date</Badge>;
	}
	if (update.state === "newer_than_target") {
		return (
			<Badge tone="info">
				Woven {host.woven_version} is newer than {update.source === "release" ? "the latest release" : "the server's bundle"}
			</Badge>
		);
	}
	if (update.state === "unavailable") {
		return (
			<Text as="span" tone="muted" size="sm" title={describeReason(update.reason)}>
				No Woven update: {describeReason(update.reason)}
			</Text>
		);
	}
	if (!access.can(HOST_VERBS.manage) || !target) {
		return <Badge tone="warning">Woven {target ? `${target} available` : "update available"}</Badge>;
	}
	return (
		<AlertDialog
			open={open}
			onOpenChange={(next) => {
				setConfirmFailed(false);
				setOpen(next);
			}}
			trigger={<Button startIcon={<MdSystemUpdateAlt aria-hidden="true" />}>Update Woven to {target}</Button>}
			title={`Update Woven to ${target}`}
			description={
				<>
					From {host.woven_version} to {target} ({describeSource(update)}). Running game servers stay up and are re-attached; Woven first waits up to
					15 minutes for running commands such as installs, updates and backups. A new runtime applies to each game server from its next restart. If
					the new version does not report healthy, it is rolled back.
				</>
			}
			actionLabel="Update Woven"
			actionPending={push.isPending}
			actionDisabled={update.previously_failed && !confirmFailed}
			onAction={() => push.mutate()}
		>
			{update.fallback ? (
				<Alert tone="warning" role="note">
					The bundled Woven cannot be used ({update.fallback_reason ?? "unavailable"}), so this is the latest release instead. It can be newer than
					this server.
				</Alert>
			) : update.source === "release" ? (
				<Alert tone="warning" role="note">
					This is the latest release; it can be newer than this server.
				</Alert>
			) : null}
			{update.previously_failed ? (
				<>
					<Alert tone="warning" role="note">
						This host already failed or rolled back {target}.
					</Alert>
					<Switch label="Try this version again" checked={confirmFailed} onCheckedChange={setConfirmFailed} />
				</>
			) : null}
			<ReleaseNotesLink url={update.notes_url} version={target} />
		</AlertDialog>
	);
}
