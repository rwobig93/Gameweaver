import { type DataColumn, DataTable } from "@/components/data";
import { Badge, Button, EmptyState } from "@/components/ui";
import { formatDateTime } from "@/lib/format/dateTime";
import type { AuditEvent } from "./api";
import { outcomeTone } from "./EventDetail";

export function eventColumns(onOpen: (event: AuditEvent) => void): DataColumn<AuditEvent>[] {
	return [
		{ id: "at", header: "When", cell: (event) => formatDateTime(event.at) },
		{ id: "actor", header: "Actor", cell: (event) => event.actor_display },
		{ id: "action", header: "Action", primary: true, cell: (event) => event.action },
		{ id: "target", header: "Target", cell: (event) => (event.target_type ? `${event.target_type} ${event.target_id ?? ""}` : "-") },
		{ id: "summary", header: "Summary", cell: (event) => event.summary || "-" },
		{ id: "outcome", header: "Outcome", cell: (event) => <Badge tone={outcomeTone(event.outcome)}>{event.outcome}</Badge> },
		{
			id: "open",
			header: "Details",
			cell: (event) => (
				<Button intent="neutral" aria-label={`Open details of ${event.action} at ${event.at}`} onClick={() => onOpen(event)}>
					Open
				</Button>
			),
		},
	];
}

export interface EventTableProps {
	events: AuditEvent[] | undefined;
	loading: boolean;
	error: { message: string; requestId?: string } | null;
	onRetry: () => void;
	onOpen: (event: AuditEvent) => void;
	viewKey: string;
	filtered: boolean;
	onClearFilters: () => void;
}

/** Audit events as a table, newest first. */
export function EventTable({ events, loading, error, onRetry, onOpen, viewKey, filtered, onClearFilters }: EventTableProps) {
	return (
		<DataTable
			label="Audit events"
			columns={eventColumns(onOpen)}
			rows={events}
			rowKey={(event) => event.id}
			loading={loading}
			error={error}
			onRetry={onRetry}
			filtered={filtered}
			onClearFilters={onClearFilters}
			empty={<EmptyState title="No events" description="Nothing has been recorded yet." />}
			viewKey={viewKey}
		/>
	);
}
