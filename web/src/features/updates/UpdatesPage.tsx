import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type ReactNode, useState } from "react";
import { type KeyValueItem, KeyValueList } from "@/components/data";
import { CollapsibleSection, PageFilterBar, PageFilterScope, usePageFilter, useSectionState } from "@/components/filter";
import { RowList, RowListItem } from "@/components/layout";
import { Alert, Badge, Button, Checkbox, CodeBlock, ErrorState, Skeleton, Text } from "@/components/ui";
import { ActionError } from "@/features/admin/ActionError";
import classes from "@/features/admin/Admin.module.css";
import { AdminPage } from "@/features/admin/AdminPage";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime, formatTime } from "@/lib/format/dateTime";
import { useTopic } from "@/lib/ws/useTopic";
import { type AttemptView, type RestoreNotice, type RollbackView, type UpdateSource, type UpdateStatus, updatesApi } from "./api";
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
	const filter = usePageFilter();
	const sections = useSectionState("admin-updates");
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

	if (query.isPending || query.isError) {
		const error = query.isError ? describeError(query.error) : null;
		return (
			<AdminPage title="Updates" width="form">
				{error === null ? (
					<Skeleton shape="block" />
				) : lastOpen ? (
					<Alert>The server is restarting to apply the update. This page reconnects by itself.</Alert>
				) : (
					<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />
				)}
			</AdminPage>
		);
	}
	const status = query.data;
	return (
		<AdminPage title="Updates" width="form">
			<PageFilterScope filter={filter} sections={sections}>
				<PageFilterBar filter={filter} sections={sections} />
				{status.maintenance ? (
					<Alert tone="warning">
						Maintenance mode: {status.maintenance_reason ?? "an update is in progress"}. Changes are refused until it ends.
					</Alert>
				) : null}
				<CollapsibleSection id="updates-server" title="This server" searchContent>
					<KeyValueList
						items={[
							{ label: "Version", value: `Gameweaver ${status.current_version}` },
							{ label: "Installed as", value: <Badge tone="neutral">{status.install_kind}</Badge> },
						]}
					/>
					{status.self_update.available ? null : (
						<Text tone="muted" size="sm">
							{status.self_update.message}
						</Text>
					)}
				</CollapsibleSection>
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
			</PageFilterScope>
		</AdminPage>
	);
}

const SOURCE_KIND: Record<UpdateSource["kind"], string> = {
	default: "the default address",
	fallback: "the fallback address",
	setting: "the address in updates.manifest_url",
};

/** The host an answer came from and which of the known addresses that is. */
function sourceText({ kind, url }: UpdateSource): string {
	const host = URL.canParse(url) ? new URL(url).host : url;
	return `${host} (${SOURCE_KIND[kind]})`;
}

function CheckSection({ status, pending, onCheck, error }: { status: UpdateStatus; pending: boolean; onCheck: () => void; error: unknown }) {
	const { check } = status;
	const facts: KeyValueItem[] = [];
	if (check.latest) {
		facts.push({
			label: "Latest release",
			value: (
				<>
					<strong>{check.latest.version}</strong>
					{check.latest.notes_url ? (
						<>
							{" - "}
							<a href={check.latest.notes_url} target="_blank" rel="noreferrer noopener">
								release notes
							</a>
						</>
					) : null}
					{check.update_available ? null : (
						<Text as="span" tone="muted">
							{" "}
							(this server is up to date)
						</Text>
					)}
				</>
			),
		});
	}
	if (check.checked_at) {
		facts.push({ label: "Checked", value: formatDateTime(check.checked_at) });
	}
	if (check.source) {
		facts.push({ label: "Answered by", value: sourceText(check.source) });
	}
	return (
		<CollapsibleSection
			id="updates-check"
			title="Update check"
			searchContent
			terms={["updates.check_enabled", "updates.manifest_url"]}
			error={Boolean(error)}
			footer={
				<Button intent="neutral" pending={pending} disabled={!check.enabled || status.maintenance} onClick={onCheck}>
					Check now
				</Button>
			}
		>
			<ActionError error={error} />
			{check.enabled ? null : (
				<Alert role="note">
					The update check is off (<code>updates.check_enabled</code>); nothing is fetched.
				</Alert>
			)}
			{facts.length > 0 ? <KeyValueList items={facts} /> : null}
			{check.fallback_reason ? (
				<Text tone="muted" size="sm">
					The default address gave no usable answer, so the fallback address was asked: {check.fallback_reason}
				</Text>
			) : null}
			{check.result === "refused" ? (
				<Alert tone="error" role="note">
					A security rule stopped the last check, and nothing from it is used: {check.error}
				</Alert>
			) : null}
			{check.result === "failed" ? (
				<Alert tone="warning" role="note">
					The last check got no usable answer: {check.error}
				</Alert>
			) : null}
			{check.result === "not_configured" ? (
				<Alert role="note">
					No release manifest URL is set (<code>updates.manifest_url</code>).
				</Alert>
			) : null}
		</CollapsibleSection>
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
		<CollapsibleSection
			id="updates-apply"
			searchContent
			error={apply.isError}
			title={`Update to ${latest.version}`}
			tone="primary"
			footer={
				<Button variant="filled" pending={apply.isPending} disabled={blocked} onClick={() => apply.mutate(latest.version)}>
					Apply {latest.version}
				</Button>
			}
		>
			<Text tone="muted" size="sm">
				The server downloads and verifies the release, enters maintenance mode,{" "}
				{precheck.ack_required ? "skips the database snapshot" : "takes a database snapshot"} and hands over to the update helper, which installs it and
				rolls back by itself if the new version does not report healthy.
			</Text>
			{precheck.problem ? (
				<>
					<Alert tone="warning" role="note">
						{precheck.problem.tool}: {precheck.problem.reason}
						{precheck.problem.required_major ? ` (needs version ${precheck.problem.required_major}` : ""}
						{precheck.problem.found_major ? `, found ${precheck.problem.found_major})` : precheck.problem.required_major ? ")" : ""}. A rollback
						could not restore the database.
					</Alert>
					<Checkbox label="I understand a rollback will not restore the database" checked={ack} onCheckedChange={setAck} />
				</>
			) : null}
			{status.check.previously_failed ? (
				<>
					<Alert tone="warning" role="note">
						{latest.version} failed on this server before and was rolled back.
					</Alert>
					<Checkbox label={`Try ${latest.version} again`} checked={confirmFailed} onCheckedChange={setConfirmFailed} />
				</>
			) : null}
			<ActionError error={apply.error} />
		</CollapsibleSection>
	);
}

const STEP_MARK: Record<string, string> = { done: "Done", current: "In progress", pending: "Waiting", failed: "Failed" };

function Progress({ attempt }: { attempt: AttemptView }) {
	const restoresDatabase = attempt.db_snapshot && (attempt.action === "rollback" || attempt.phase === "restoring" || attempt.db_restored === true);
	const steps = phaseSteps(attempt.action, attempt.phase, restoresDatabase);
	const verb = attempt.action === "rollback" ? "Rollback" : "Update";
	return (
		<CollapsibleSection id="updates-progress" title={`${verb} progress`} searchContent pinned={!attempt.terminal}>
			<div className={classes.between}>
				<strong>
					{verb} from {attempt.from} to {attempt.to}
				</strong>
				{attempt.terminal ? (
					<Badge tone={attempt.outcome === "succeeded" ? "success" : "error"}>{attempt.outcome ?? "ended"}</Badge>
				) : (
					<Badge tone="info">{attempt.phase}</Badge>
				)}
			</div>
			<RowList ordered aria-label="Steps">
				{steps.map((step) => (
					<RowListItem
						key={step.key}
						aria-current={step.state === "current" ? "step" : undefined}
						status={
							<Badge tone={step.state === "done" ? "success" : step.state === "failed" ? "error" : step.state === "current" ? "info" : "neutral"}>
								{STEP_MARK[step.state]}
							</Badge>
						}
					>
						{step.label}
					</RowListItem>
				))}
			</RowList>
			{attempt.terminal ? (
				<Alert tone={attempt.outcome === "succeeded" ? "success" : "warning"}>{outcomeText(attempt.outcome ?? null, attempt.to, attempt.from)}</Alert>
			) : null}
			{attempt.reason ? (
				<Text tone="muted" size="sm">
					Reason: {attempt.reason}
				</Text>
			) : null}
			{attempt.ack_no_db_rollback ? (
				<Text tone="muted" size="sm">
					{attempt.ack_no_db_rollback.by} acknowledged that the database is not restored ({formatDateTime(attempt.ack_no_db_rollback.at)})
				</Text>
			) : null}
			{attempt.log.length > 0 ? (
				<div className={classes.log} role="log" aria-label="Update log">
					<CodeBlock code={attempt.log.map((line) => `${formatTime(line.at)}  ${line.message}`).join("\n")} label="update log" />
				</div>
			) : null}
		</CollapsibleSection>
	);
}

function RollbackSection({ rollback, disabled, onStarted }: { rollback: RollbackView; disabled: boolean; onStarted: () => void }) {
	const [ack, setAck] = useState(false);
	const run = useMutation({ mutationFn: () => updatesApi.rollback(ack), onSuccess: onStarted });
	if (rollback.mode === "none") {
		return rollback.reason && rollback.to_version ? <Alert role="note">{rollback.reason}</Alert> : null;
	}
	const binaryOnly = rollback.mode === "binary_only";
	return (
		<CollapsibleSection
			id="updates-rollback"
			searchContent
			error={run.isError}
			title="Rollback"
			tone="error"
			footer={
				<Button intent="error" pending={run.isPending} disabled={disabled || (binaryOnly && !ack)} onClick={() => run.mutate()}>
					Roll back
				</Button>
			}
		>
			<strong>Roll back to {rollback.to_version}</strong>
			{binaryOnly ? (
				<>
					<Alert tone="warning" role="note">
						{rollback.reason}
					</Alert>
					<Checkbox label="I understand the database is not restored" checked={ack} onCheckedChange={setAck} />
				</>
			) : (
				<Text tone="muted" size="sm">
					Puts {rollback.to_version} back and restores the database snapshot taken before the update. Changes made since then are undone, except the
					audit log; everyone is signed out.
					{rollback.db_window_ends_at ? ` Offered until ${formatDateTime(rollback.db_window_ends_at)}.` : ""}
				</Text>
			)}
			<ActionError error={run.error} />
		</CollapsibleSection>
	);
}

function RestoreNoticeSection({ notice, onDismissed }: { notice: RestoreNotice; onDismissed: () => void }) {
	const dismiss = useMutation({ mutationFn: () => updatesApi.dismissRestore(notice.id), onSuccess: onDismissed });
	return (
		<CollapsibleSection
			id={`updates-restore-${notice.id}`}
			searchContent
			pinned
			error={dismiss.isError}
			title="Database restored"
			footer={
				<Button intent="neutral" pending={dismiss.isPending} onClick={() => dismiss.mutate()}>
					Dismiss
				</Button>
			}
		>
			<strong>Database restored {formatDateTime(notice.restored_at)}</strong>
			<Text tone="muted" size="sm">
				{notice.carried_over} audit entries were kept, {notice.sessions_revoked} sessions were signed out and {notice.tokens_revoked} API tokens were
				revoked again.
			</Text>
			{notice.undone.length > 0 ? (
				<>
					<Text>These account and permission changes were undone; make them again if they are still wanted:</Text>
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
		</CollapsibleSection>
	);
}
