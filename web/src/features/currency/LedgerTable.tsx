import { EmptyState } from "@/components/ui";
import { formatDateTime } from "@/lib/format/dateTime";
import type { LedgerEntry } from "./api";
import classes from "./Currency.module.css";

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
	if (entries.length === 0) {
		return <EmptyState title="No transactions yet" description={`Changes to your ${name} appear here.`} />;
	}
	return (
		<div className={classes.tableWrap}>
			<table className={classes.table}>
				<caption className="gw-sr-only">{name} transactions</caption>
				<thead>
					<tr>
						<th scope="col">When</th>
						<th scope="col">What</th>
						<th scope="col">Note</th>
						<th scope="col" className={classes.amount}>
							{name}
						</th>
					</tr>
				</thead>
				<tbody>
					{entries.map((entry) => (
						<tr key={entry.id}>
							<td>{formatDateTime(entry.at)}</td>
							<th scope="row">{KIND_LABELS[entry.kind] ?? entry.kind}</th>
							<td>{entry.note}</td>
							<td className={classes.amount}>{entry.amount > 0 ? `+${entry.amount}` : String(entry.amount)}</td>
						</tr>
					))}
				</tbody>
			</table>
		</div>
	);
}
