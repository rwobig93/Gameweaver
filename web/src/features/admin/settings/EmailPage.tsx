import { useQuery } from "@tanstack/react-query";
import { KeyValueList, SimpleTable } from "@/components/data";
import { CollapsibleSection, PageFilterBar, PageFilterScope, usePageFilter, useSectionState } from "@/components/filter";
import { Alert, Badge, type BadgeTone, ErrorState, Skeleton } from "@/components/ui";
import { SmtpSettingsForm } from "@/features/email";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { queryClient } from "@/lib/api/queryClient";
import { AdminPage } from "../AdminPage";
import { adminSettingsApi, type SmtpStatusView } from "./api";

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
	const filter = usePageFilter();
	const sections = useSectionState("admin-email");
	return (
		<AdminPage title="Email" width="form">
			<PageFilterScope filter={filter} sections={sections}>
				<PageFilterBar filter={filter} sections={sections} />
				<StatusPanel />
				<CollapsibleSection id="email-smtp" title="SMTP settings">
					<SmtpSettingsForm defaultRecipient={defaultRecipient} onVerifiedChange={(verified) => (verified ? refreshStatus() : undefined)} />
				</CollapsibleSection>
				<FailedMessages />
			</PageFilterScope>
		</AdminPage>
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
		<CollapsibleSection id="email-status" title="Delivery status" searchContent pinned={status.data.certificate_verification_off}>
			<KeyValueList
				items={[
					{ label: "Status", value: <Badge tone={tone}>{label}</Badge> },
					{ label: "Queued", value: queued },
					{ label: "Sent", value: sent },
					{ label: "Failed", value: failed },
				]}
			/>
			{status.data.status !== "verified" ? (
				<Alert role="note">Invitations and password reset stay off until a test email has been delivered with the saved settings.</Alert>
			) : null}
			{status.data.certificate_verification_off ? (
				<Alert tone="warning" role="alert">
					The saved settings trust all certificates, so the relay is not verified. Paste its CA certificate instead and turn this off.
				</Alert>
			) : null}
		</CollapsibleSection>
	);
}

function FailedMessages() {
	const failed = useQuery({ queryKey: queryKeys.admin.smtpOutbox(), queryFn: () => adminSettingsApi.failedOutbox(), retry: false, staleTime: 0 });
	if (failed.isPending || failed.isError || failed.data.length === 0) {
		return null;
	}
	return (
		<CollapsibleSection id="email-failed" title="Messages that failed to send" flush searchContent>
			<SimpleTable
				caption="Messages that failed to send"
				columns={[
					{ id: "to", header: "To", primary: true, cell: (entry) => entry.to },
					{ id: "template", header: "Message", cell: (entry) => entry.template },
					{ id: "attempts", header: "Attempts", align: "end", cell: (entry) => entry.attempts },
					{ id: "error", header: "Last error", cell: (entry) => entry.last_error ?? "" },
				]}
				rows={failed.data}
				rowKey={(entry) => String(entry.id)}
			/>
		</CollapsibleSection>
	);
}
