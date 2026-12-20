import { useQuery } from "@tanstack/react-query";
import { Badge, type BadgeTone, ErrorState, SectionHeader, Skeleton } from "@/components/ui";
import { SmtpSettingsForm } from "@/features/email";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { queryClient } from "@/lib/api/queryClient";
import { adminSettingsApi, type SmtpStatusView } from "./api";
import classes from "./Settings.module.css";

const STATUS_TEXT: Record<SmtpStatusView["status"], { label: string; tone: BadgeTone }> = {
	unconfigured: { label: "Not set up", tone: "error" },
	configured: { label: "Saved, not checked", tone: "warning" },
	validated: { label: "Connection checked, no test email sent", tone: "warning" },
	verified: { label: "Verified", tone: "success" },
};

function refreshStatus(): void {
	void queryClient.invalidateQueries({ queryKey: queryKeys.admin.smtpStatus() });
	void queryClient.invalidateQueries({ queryKey: queryKeys.admin.smtpOutbox() });
	void queryClient.invalidateQueries({ queryKey: queryKeys.session.all() });
}

/** Email (SMTP) administration: the settings form with its checks, the derived status and messages that failed to send. */
export function EmailPage({ defaultRecipient }: { defaultRecipient: string }) {
	return (
		<div className={classes.page}>
			<StatusPanel />
			<section className={classes.section} aria-label="Email settings">
				<SmtpSettingsForm defaultRecipient={defaultRecipient} onVerifiedChange={(verified) => (verified ? refreshStatus() : undefined)} />
			</section>
			<FailedMessages />
		</div>
	);
}

function StatusPanel() {
	const status = useQuery({ queryKey: queryKeys.admin.smtpStatus(), queryFn: () => adminSettingsApi.smtpStatus(), retry: false, staleTime: 0 });
	if (status.isPending) {
		return <Skeleton shape="block" />;
	}
	if (status.isError) {
		return (
			<ErrorState
				message={status.error instanceof ApiError ? status.error.message : "Could not load the email status"}
				onRetry={() => void status.refetch()}
			/>
		);
	}
	const { label, tone } = STATUS_TEXT[status.data.status];
	const { queued, sent, failed } = status.data.outbox;
	return (
		<section className={classes.section} aria-label="Email status">
			<div className={classes.row}>
				<span>
					Status: <Badge tone={tone}>{label}</Badge>
				</span>
				<span>
					Queued {queued}, sent {sent}, failed {failed}
				</span>
			</div>
			{status.data.status !== "verified" ? (
				<p className={classes.hint}>Invitations and password reset stay off until a test email has been delivered with the saved settings.</p>
			) : null}
			{status.data.certificate_verification_off ? (
				<p role="alert" className={classes.warning}>
					The saved settings trust all certificates, so the relay is not verified. Paste its CA certificate instead and turn this off.
				</p>
			) : null}
		</section>
	);
}

function FailedMessages() {
	const failed = useQuery({ queryKey: queryKeys.admin.smtpOutbox(), queryFn: () => adminSettingsApi.failedOutbox(), retry: false, staleTime: 0 });
	if (failed.isPending || failed.isError || failed.data.length === 0) {
		return null;
	}
	return (
		<section className={classes.section} aria-label="Failed messages">
			<SectionHeader title="Messages that failed to send" level={3} />
			<table className={classes.table}>
				<thead>
					<tr>
						<th scope="col">To</th>
						<th scope="col">Message</th>
						<th scope="col">Attempts</th>
						<th scope="col">Last error</th>
					</tr>
				</thead>
				<tbody>
					{failed.data.map((entry) => (
						<tr key={entry.id}>
							<td>{entry.to}</td>
							<td>{entry.template}</td>
							<td>{entry.attempts}</td>
							<td>{entry.last_error ?? ""}</td>
						</tr>
					))}
				</tbody>
			</table>
		</section>
	);
}
