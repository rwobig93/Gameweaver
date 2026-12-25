import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { Section } from "@/components/layout";
import { Button, EmptyState, ErrorState, Skeleton, Text, TextField } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import classes from "../Admin.module.css";
import { AdminPage } from "../AdminPage";
import type { AuditEvent } from "./api";
import { auditApi } from "./api";
import { EventDetail } from "./EventDetail";
import { EventTable } from "./EventTable";

/** Looks up the audit events of one request id, as quoted in an error message. */
export function TroubleshootPage({ requestId }: { requestId: string | undefined }) {
	const navigate = useNavigate();
	const [text, setText] = useState(requestId ?? "");
	const [open, setOpen] = useState<AuditEvent | null>(null);
	const query = useQuery({
		queryKey: [...queryKeys.admin.audit(), "request", requestId],
		queryFn: () => auditApi.page({ request_id: requestId }, undefined, 100),
		enabled: requestId !== undefined,
		retry: false,
	});
	const submit = (event: FormEvent): void => {
		event.preventDefault();
		void navigate({ to: "/admin/troubleshoot", search: (text.trim() ? { request_id: text.trim() } : {}) as never });
	};

	return (
		<AdminPage title="Troubleshooting">
			<Section title="Request lookup">
				<form onSubmit={submit} className={classes.form} aria-label="Request lookup">
					<TextField
						label="Request id"
						value={text}
						maxLength={128}
						autoComplete="off"
						hint="Error messages end with a request id. Paste it here to see what the server recorded for that request."
						onChange={(event) => setText(event.target.value)}
					/>
					<div>
						<Button type="submit" variant="filled" disabled={text.trim() === ""}>
							Look up
						</Button>
					</div>
				</form>
				<Text tone="muted" size="sm">
					Logs are not shown in the browser. To see everything the server logged for a request, search its log output for the request id (for example{" "}
					<code>journalctl -u gw-server | grep &lt;id&gt;</code> or the log file on the server host).
				</Text>
			</Section>
			{requestId === undefined ? null : (
				<Section title="Events" flush>
					{query.isPending ? (
						<Skeleton shape="block" />
					) : query.isError ? (
						<ErrorState message={describeError(query.error).message} onRetry={() => void query.refetch()} />
					) : query.data.items.length === 0 ? (
						<EmptyState
							level={3}
							title="No audit events for this request"
							description="Only requests that changed something or were refused are audited. Search the server log for the id to see the rest."
						/>
					) : (
						<EventTable
							events={query.data.items}
							loading={false}
							error={null}
							onRetry={() => void query.refetch()}
							onOpen={setOpen}
							viewKey={requestId}
							filtered
							onClearFilters={() => void navigate({ to: "/admin/troubleshoot", search: {} as never })}
						/>
					)}
				</Section>
			)}
			<EventDetail event={open} onClose={() => setOpen(null)} />
		</AdminPage>
	);
}
