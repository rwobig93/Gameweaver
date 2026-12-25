import { SimpleTable } from "@/components/data";
import { EmptyState } from "@/components/ui";
import { formatDateTime } from "@/lib/format/dateTime";
import type { LedgerEntry } from "./api";

export const KIND_LABELS: Record<string, string> = {
	grant: "Starting balance",
	create: "Server created",
	delete_refund: "Server deleted, refunded",
	ownership_transfer_out: "Server handed over, refunded",
	ownership_transfer_in: "Server taken over",
	admin_adjust: "Adjusted by an administrator",
};

export interface LedgerTableProps {
	entries: readonly LedgerEntry[];
	/** What the currency is called, for the amount column. */
	name: string;
}

/** Ledger rows, newest first as the server sends them; a debit is negative. */
export function LedgerTable({ entries, name }: LedgerTableProps) {
	return (
		<SimpleTable
			caption={`${name} transactions`}
			rows={entries}
			rowKey={(entry) => entry.id}
			empty={<EmptyState level={3} title="No transactions yet" description={`Changes to your ${name} appear here.`} />}
			columns={[
				{ id: "when", header: "When", cell: (entry) => formatDateTime(entry.at) },
				{ id: "what", header: "What", primary: true, cell: (entry) => KIND_LABELS[entry.kind] ?? entry.kind },
				{ id: "note", header: "Note", cell: (entry) => entry.note },
				{ id: "amount", header: name, align: "end", cell: (entry) => (entry.amount > 0 ? `+${entry.amount}` : String(entry.amount)) },
			]}
		/>
	);
}
