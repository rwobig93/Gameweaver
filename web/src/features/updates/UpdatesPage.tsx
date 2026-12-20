import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type ReactNode, useState } from "react";
import { Badge, Button, ErrorState, Skeleton } from "@/components/ui";
import { ActionError } from "@/features/admin/ActionError";
import classes from "@/features/admin/Admin.module.css";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime, formatTime } from "@/lib/format/dateTime";
import { useTopic } from "@/lib/ws/useTopic";
import { type AttemptView, type RestoreNotice, type RollbackView, type UpdateStatus, updatesApi } from "./api";
import { outcomeText, phaseSteps } from "./phases";

/** Polling interval while an attempt is open or the server restarts. */
export const OPEN_POLL_MS = 2000;

function isOpen(status: UpdateStatus | undefined): boolean {
	return Boolean(status && (status.maintenance || (status.attempt && !status.attempt.terminal)));
}

/**
 * Admin > Updates: the running version, the update check, apply with its pre-check, live progress and rollback.
 * `children` are further sections (such as Woven updates), mounted by the route below the server's own.
 */
export function UpdatesPage({ children }: { children?: ReactNode }) {
	const queryClient = useQueryClient();
	const [lastOpen, setLastOpen] = useState(false);
	const query = useQuery({
		queryKey: queryKeys.updates.status(),
		queryFn: () => updatesApi.status(),
		retry: false,
		staleTime: 0,
		refetchInterval: (state) => (isOpen(state.state.data) || (lastOpen && state.state.status === "error") ? OPEN_POLL_MS : false),
	});
	const refresh = () => queryClient.invalidateQueries({ queryKey: queryKeys.updates.status() });
	useTopic("system", (payload) => {
		if (payload.type === "update_status_changed") {
			void refresh();
		}
	});
	const open = isOpen(query.data);
	if (open !== lastOpen && query.data) {
		setLastOpen(open);
	}
	const check = useMutation({
		mutationFn: () => updatesApi.check(),
		onSuccess: (status) => queryClient.setQueryData(queryKeys.updates.status(), status),
	});

	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		if (lastOpen) {
			return (
				<div className={classes.page}>
					<h1>Updates</h1>
					<p role="status">The server is restarting to apply the update. This page reconnects by itself.</p>
				</div>
			);
		}
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}
	const status = query.data;
	return (
		<div className={classes.page}>
			<h1>Updates</h1>
			{status.maintenance ? (
				<p className={classes.warning} role="status">
					Maintenance mode: {status.maintenance_reason ?? "an update is in progress"}. Changes are refused until it ends.
				</p>
			) : null}
			<section className={classes.section} aria-label="This server">
				<div className={classes.row}>
					<strong>Gameweaver {status.current_version}</strong>
					<Badge tone="neutral">{status.install_kind}</Badge>
				</div>
				{status.self_update.available ? null : <p className={classes.hint}>{status.self_update.message}</p>}
			</section>
			<CheckSection status={status} pending={check.isPending} onCheck={() => check.mutate()} error={check.error} />
			{status.attempt && !status.attempt.terminal ? (
				<Progress attempt={status.attempt} />
			) : (
				<ApplySection status={status} onStarted={() => void refresh()} />
			)}
			{status.attempt?.terminal ? <Progress attempt={status.attempt} /> : null}
			<RollbackSection rollback={status.rollback} disabled={open} onStarted={() => void refresh()} />
			{status.restores.map((notice) => (
				<RestoreNoticeSection key={notice.id} notice={notice} onDismissed={() => void refresh()} />
			))}
			{children}
		</div>
	);
}

function CheckSection({ status, pending, onCheck, error }: { status: UpdateStatus; pending: boolean; onCheck: () => void; error: unknown }) {
	const { check } = status;
	return (
		<section className={classes.section} aria-label="Update check">
			<div className={classes.row}>
				<strong>Update check</strong>
				<Button variant="outlined" pending={pending} disabled={!check.enabled || status.maintenance} onClick={onCheck}>
					Check now
				</Button>
			</div>
			<ActionError error={error} />
			{check.enabled ? null : <p className={classes.hint}>The update check is off (updates.check_enabled); nothing is fetched.</p>}
			{check.latest ? (
				<p>
					Latest release: <strong>{check.latest.version}</strong>
					{check.latest.notes_url ? (
						<>
							{" - "}
							<a href={check.latest.notes_url} target="_blank" rel="noreferrer noopener">
								release notes
							</a>
						</>
					) : null}
					{check.update_available ? null : <span className={classes.muted}> (this server is up to date)</span>}
				</p>
			) : null}
			{check.result === "refused" ? <p className={classes.alert}>The release manifest failed verification and was ignored: {check.error}</p> : null}
			{check.result === "failed" ? <p className={classes.warning}>The last check could not reach the release server: {check.error}</p> : null}
			{check.result === "not_configured" ? <p className={classes.hint}>No release manifest URL is set (updates.manifest_url).</p> : null}
			{check.checked_at ? <p className={classes.hint}>Checked {formatDateTime(check.checked_at)}</p> : null}
		</section>
	);
}

function ApplySection({ status, onStarted }: { status: UpdateStatus; onStarted: () => void }) {
	const [ack, setAck] = useState(false);
	const [confirmFailed, setConfirmFailed] = useState(false);
	const apply = useMutation({
		mutationFn: (version: string) => updatesApi.apply({ version, ack_no_db_rollback: ack, confirm_failed_version: confirmFailed }),
		onSuccess: onStarted,
	});
	const latest = status.check.latest;
	if (!status.check.update_available || !latest || !status.self_update.available) {
		return null;
	}
	const { precheck } = status;
	const blocked = (precheck.ack_required && !ack) || (status.check.previously_failed && !confirmFailed);
	return (
		<section className={classes.section} aria-label="Apply update">
			<strong>Update to {latest.version}</strong>
			<p className={classes.hint}>
				The server downloads and verifies the release, enters maintenance mode,{" "}
				{precheck.ack_required ? "skips the database snapshot" : "takes a database snapshot"} and hands over to the update helper, which installs it and
				rolls back by itself if the new version does not report healthy.
			</p>
			{precheck.problem ? (
				<div>
					<p className={classes.warning}>
						{precheck.problem.tool}: {precheck.problem.reason}
						{precheck.problem.required_major ? ` (needs version ${precheck.problem.required_major}` : ""}
						{precheck.problem.found_major ? `, found ${precheck.problem.found_major})` : precheck.problem.required_major ? ")" : ""}. A rollback
						could not restore the database.
					</p>
					<label>
						<input type="checkbox" checked={ack} onChange={(event) => setAck(event.target.checked)} /> I understand a rollback will not restore the
						database
					</label>
				</div>
			) : null}
			{status.check.previously_failed ? (
				<div>
					<p className={classes.warning}>{latest.version} failed on this server before and was rolled back.</p>
					<label>
						<input type="checkbox" checked={confirmFailed} onChange={(event) => setConfirmFailed(event.target.checked)} /> Try {latest.version}{" "}
						again
					</label>
				</div>
			) : null}
			<ActionError error={apply.error} />
			<div className={classes.actions}>
				<Button variant="filled" pending={apply.isPending} disabled={blocked} onClick={() => apply.mutate(latest.version)}>
					Apply {latest.version}
				</Button>
			</div>
		</section>
	);
}

const STEP_MARK: Record<string, string> = { done: "Done", current: "In progress", pending: "Waiting", failed: "Failed" };

function Progress({ attempt }: { attempt: AttemptView }) {
	const restoresDatabase = attempt.db_snapshot && (attempt.action === "rollback" || attempt.phase === "restoring" || attempt.db_restored === true);
	const steps = phaseSteps(attempt.action, attempt.phase, restoresDatabase);
	const verb = attempt.action === "rollback" ? "Rollback" : "Update";
	return (
		<section className={classes.section} aria-label={`${verb} progress`}>
			<div className={classes.row}>
				<strong>
					{verb} from {attempt.from} to {attempt.to}
				</strong>
				{attempt.terminal ? (
					<Badge tone={attempt.outcome === "succeeded" ? "success" : "error"}>{attempt.outcome ?? "ended"}</Badge>
				) : (
					<Badge tone="info">{attempt.phase}</Badge>
				)}
			</div>
			<ol className={classes.stack} aria-label="Steps">
				{steps.map((step) => (
					<li key={step.key} aria-current={step.state === "current" ? "step" : undefined}>
						<Badge tone={step.state === "done" ? "success" : step.state === "failed" ? "error" : step.state === "current" ? "info" : "neutral"}>
							{STEP_MARK[step.state]}
						</Badge>{" "}
						{step.label}
					</li>
				))}
			</ol>
			{attempt.terminal ? <p role="status">{outcomeText(attempt.outcome ?? null, attempt.to, attempt.from)}</p> : null}
			{attempt.reason ? <p className={classes.hint}>Reason: {attempt.reason}</p> : null}
			{attempt.ack_no_db_rollback ? (
				<p className={classes.hint}>
					{attempt.ack_no_db_rollback.by} acknowledged that the database is not restored ({formatDateTime(attempt.ack_no_db_rollback.at)})
				</p>
			) : null}
			{attempt.log.length > 0 ? (
				<pre className={classes.mono} role="log" aria-label="Update log">
					{attempt.log.map((line) => `${formatTime(line.at)}  ${line.message}`).join("\n")}
				</pre>
			) : null}
		</section>
	);
}

function RollbackSection({ rollback, disabled, onStarted }: { rollback: RollbackView; disabled: boolean; onStarted: () => void }) {
	const [ack, setAck] = useState(false);
	const run = useMutation({ mutationFn: () => updatesApi.rollback(ack), onSuccess: onStarted });
	if (rollback.mode === "none") {
		return rollback.reason && rollback.to_version ? <p className={classes.hint}>{rollback.reason}</p> : null;
	}
	const binaryOnly = rollback.mode === "binary_only";
	return (
		<section className={classes.section} aria-label="Rollback">
			<strong>Roll back to {rollback.to_version}</strong>
			{binaryOnly ? (
				<>
					<p className={classes.warning}>{rollback.reason}</p>
					<label>
						<input type="checkbox" checked={ack} onChange={(event) => setAck(event.target.checked)} /> I understand the database is not restored
					</label>
				</>
			) : (
				<p className={classes.hint}>
					Puts {rollback.to_version} back and restores the database snapshot taken before the update. Changes made since then are undone, except the
					audit log; everyone is signed out.
					{rollback.db_window_ends_at ? ` Offered until ${formatDateTime(rollback.db_window_ends_at)}.` : ""}
				</p>
			)}
			<ActionError error={run.error} />
			<div className={classes.actions}>
				<Button variant="outlined" intent="error" pending={run.isPending} disabled={disabled || (binaryOnly && !ack)} onClick={() => run.mutate()}>
					Roll back
				</Button>
			</div>
		</section>
	);
}

function RestoreNoticeSection({ notice, onDismissed }: { notice: RestoreNotice; onDismissed: () => void }) {
	const dismiss = useMutation({ mutationFn: () => updatesApi.dismissRestore(notice.id), onSuccess: onDismissed });
	return (
		<section className={classes.section} aria-label="Database restored">
			<div className={classes.row}>
				<strong>Database restored {formatDateTime(notice.restored_at)}</strong>
				<Button variant="outlined" pending={dismiss.isPending} onClick={() => dismiss.mutate()}>
					Dismiss
				</Button>
			</div>
			<p className={classes.hint}>
				{notice.carried_over} audit entries were kept, {notice.sessions_revoked} sessions were signed out and {notice.tokens_revoked} API tokens were
				revoked again.
			</p>
			{notice.undone.length > 0 ? (
				<>
					<p>These account and permission changes were undone; make them again if they are still wanted:</p>
					<ul aria-label="Undone changes">
						{notice.undone.map((change) => (
							<li key={`${change.at}-${change.action}-${change.target_id ?? ""}`}>
								{formatDateTime(change.at)} - <code>{change.action}</code> by {change.actor}: {change.summary}
							</li>
						))}
					</ul>
				</>
			) : null}
			<ActionError error={dismiss.error} />
		</section>
	);
}
