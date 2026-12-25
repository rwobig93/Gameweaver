import { KeyValueList, SimpleTable } from "@/components/data";
import { Stack } from "@/components/layout";
import { Badge, Dialog, Text } from "@/components/ui";
import { formatDateTime } from "@/lib/format/dateTime";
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
				<Stack>
					<KeyValueList
						label="Event details"
						items={[
							{ label: "When", value: formatDateTime(event.at) },
							{
								label: "Actor",
								value: (
									<>
										{event.actor_display}{" "}
										<Text as="span" tone="muted">
											({event.actor_type})
										</Text>
									</>
								),
							},
							{ label: "Target", value: event.target_type ? `${event.target_type} ${event.target_id ?? ""}` : "-" },
							{ label: "Outcome", value: <Badge tone={outcomeTone(event.outcome)}>{event.outcome}</Badge> },
							{ label: "Address", value: event.ip ?? "-" },
							{
								label: "Request id",
								value: (
									<Text as="span" mono>
										{event.request_id ?? "-"}
									</Text>
								),
							},
						]}
					/>
					{changes.length > 0 ? (
						<SimpleTable
							caption="Changes"
							showCaption
							columns={[
								{ id: "field", header: "Field", primary: true, cell: (change) => change.field },
								{ id: "before", header: "Before", cell: (change) => show(change.before) },
								{ id: "after", header: "After", cell: (change) => show(change.after) },
							]}
							rows={changes}
							rowKey={(change) => change.field}
						/>
					) : (
						<Text tone="muted" size="sm">
							No field changes were recorded.
						</Text>
					)}
				</Stack>
			) : null}
		</Dialog>
	);
}
