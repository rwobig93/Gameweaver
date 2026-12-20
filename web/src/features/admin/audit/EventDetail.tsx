import { Badge, Dialog } from "@/components/ui";
import { formatDateTime } from "@/lib/format/dateTime";
import classes from "../Admin.module.css";
import type { AuditEvent } from "./api";

interface Change {
	field: string;
	before: unknown;
	after: unknown;
}

function show(value: unknown): string {
	if (value === null || value === undefined) {
		return "-";
	}
	return typeof value === "string" ? value : JSON.stringify(value);
}

/** The `{field: {before, after}}` object of an event as rows; anything else yields none. */
export function changesOf(event: AuditEvent): Change[] {
	const raw = event.changes;
	if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
		return [];
	}
	return Object.entries(raw as Record<string, unknown>).map(([field, value]) => {
		const pair = (typeof value === "object" && value !== null ? value : {}) as { before?: unknown; after?: unknown };
		return { field, before: pair.before, after: pair.after };
	});
}

export function outcomeTone(outcome: string): "success" | "warning" | "error" {
	if (outcome === "success") {
		return "success";
	}
	return outcome === "denied" ? "warning" : "error";
}

/** A dialog with everything recorded about one event, including the change diff. */
export function EventDetail({ event, onClose }: { event: AuditEvent | null; onClose: () => void }) {
	const changes = event ? changesOf(event) : [];
	return (
		<Dialog
			open={event !== null}
			onOpenChange={(open) => (open ? undefined : onClose())}
			title={event ? event.action : "Event"}
			description={event?.summary || undefined}
		>
			{event ? (
				<div className={classes.stack}>
					<dl aria-label="Event details">
						<dt>When</dt>
						<dd>{formatDateTime(event.at)}</dd>
						<dt>Actor</dt>
						<dd>
							{event.actor_display} <span className={classes.muted}>({event.actor_type})</span>
						</dd>
						<dt>Target</dt>
						<dd>{event.target_type ? `${event.target_type} ${event.target_id ?? ""}` : "-"}</dd>
						<dt>Outcome</dt>
						<dd>
							<Badge tone={outcomeTone(event.outcome)}>{event.outcome}</Badge>
						</dd>
						<dt>Address</dt>
						<dd>{event.ip ?? "-"}</dd>
						<dt>Request id</dt>
						<dd className={classes.mono}>{event.request_id ?? "-"}</dd>
					</dl>
					{changes.length > 0 ? (
						<table className={classes.diff}>
							<caption>Changes</caption>
							<thead>
								<tr>
									<th scope="col">Field</th>
									<th scope="col">Before</th>
									<th scope="col">After</th>
								</tr>
							</thead>
							<tbody>
								{changes.map((change) => (
									<tr key={change.field}>
										<th scope="row">{change.field}</th>
										<td>{show(change.before)}</td>
										<td>{show(change.after)}</td>
									</tr>
								))}
							</tbody>
						</table>
					) : (
						<p className={classes.hint}>No field changes were recorded.</p>
					)}
				</div>
			) : null}
		</Dialog>
	);
}
