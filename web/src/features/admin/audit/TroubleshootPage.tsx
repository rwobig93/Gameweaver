import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { Button, EmptyState, ErrorState, Skeleton, TextField } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import classes from "../Admin.module.css";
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
		<div className={classes.page}>
			<h1>Troubleshooting</h1>
			<form onSubmit={submit} className={classes.section} aria-label="Request lookup">
				<TextField
					label="Request id"
					value={text}
					maxLength={128}
					autoComplete="off"
					hint="Error messages end with a request id. Paste it here to see what the server recorded for that request."
					onChange={(event) => setText(event.target.value)}
				/>
				<div className={classes.actions}>
					<Button type="submit" variant="filled" disabled={text.trim() === ""}>
						Look up
					</Button>
				</div>
			</form>
			{requestId === undefined ? null : query.isPending ? (
				<Skeleton shape="block" />
			) : query.isError ? (
				<ErrorState message={describeError(query.error).message} onRetry={() => void query.refetch()} />
			) : query.data.items.length === 0 ? (
				<EmptyState
					title="No audit events for this request"
					description="Only requests that changed something or were refused are audited. Search the server log for the id to see the rest."
				/>
			) : (
				<>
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
					<EventDetail event={open} onClose={() => setOpen(null)} />
				</>
			)}
			<p className={classes.hint}>
				Logs are not shown in the browser. To see everything the server logged for a request, search its log output for the request id (for example{" "}
				<code>journalctl -u gw-server | grep &lt;id&gt;</code> or the log file on the server host).
			</p>
		</div>
	);
}
