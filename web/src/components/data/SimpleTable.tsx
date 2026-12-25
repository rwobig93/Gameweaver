import type { ReactNode } from "react";
import { cx } from "@/components/ui/cx";
import { useMediaQuery } from "@/features/theme/mediaStore";
import { CARD_QUERY } from "./DataTable";
import classes from "./SimpleTable.module.css";

export interface SimpleColumn<T> {
	id: string;
	header: string;
	cell: (row: T) => ReactNode;
	align?: "end" | undefined;
	/** Keeps the cells of the table on one line, for short values and row actions; cards below 768px still wrap. */
	nowrap?: boolean | undefined;
	/** Marks the column that names the row: a row header in the table and the card title below 768px. */
	primary?: boolean | undefined;
	/** Keeps the header for assistive technology only, for an actions column. */
	hideHeader?: boolean | undefined;
}

export interface SimpleTableProps<T> {
	/** Accessible name of the table. */
	caption: string;
	/** Shows the caption as a title above the table. */
	showCaption?: boolean;
	columns: readonly SimpleColumn<T>[];
	rows: readonly T[];
	rowKey: (row: T) => string;
	/** Shown instead of the table when there are no rows. */
	empty?: ReactNode;
	/** Limits the height and scrolls the rows under a fixed header. */
	scroll?: boolean;
}

/** A small table without sorting or paging; below 768px each row becomes a card. */
export function SimpleTable<T>({ caption, showCaption = false, columns, rows, rowKey, empty, scroll = false }: SimpleTableProps<T>) {
	const cards = useMediaQuery(CARD_QUERY);

	if (rows.length === 0) {
		return empty ?? <p className={classes.none}>Nothing to show</p>;
	}

	if (cards) {
		const primary = columns.find((column) => column.primary) ?? columns[0];
		return (
			<div className={cx(classes.frame, scroll ? classes.scroll : undefined)}>
				{showCaption ? (
					<p className={classes.title} aria-hidden="true">
						{caption}
					</p>
				) : null}
				<ul className={classes.cards} aria-label={caption}>
					{rows.map((row) => (
						<li key={rowKey(row)} className={classes.card}>
							<div className={classes.cardTitle}>{primary?.cell(row)}</div>
							<dl className={classes.fields}>
								{columns
									.filter((column) => column !== primary)
									.map((column) => (
										<div key={column.id} className={column.hideHeader ? classes.actions : classes.field}>
											<dt className={column.hideHeader ? "gw-sr-only" : undefined}>{column.header}</dt>
											<dd>{column.cell(row)}</dd>
										</div>
									))}
							</dl>
						</li>
					))}
				</ul>
			</div>
		);
	}

	const table = (
		<table className={classes.table}>
			<caption className={showCaption ? classes.title : "gw-sr-only"}>{caption}</caption>
			<thead>
				<tr>
					{columns.map((column) => (
						<th key={column.id} scope="col" className={cx(column.align === "end" && classes.end)}>
							{column.hideHeader ? <span className="gw-sr-only">{column.header}</span> : column.header}
						</th>
					))}
				</tr>
			</thead>
			<tbody>
				{rows.map((row) => (
					<tr key={rowKey(row)}>
						{columns.map((column) => {
							const Cell = column.primary ? "th" : "td";
							return (
								<Cell
									key={column.id}
									scope={column.primary ? "row" : undefined}
									className={cx(column.align === "end" && classes.end, column.nowrap && classes.nowrap)}
								>
									{column.cell(row)}
								</Cell>
							);
						})}
					</tr>
				))}
			</tbody>
		</table>
	);

	// A scrolling box has to be reachable from the keyboard
	const scrolling = scroll ? { role: "region", "aria-label": `${caption}, scrollable`, tabIndex: 0 } : {};
	return (
		<div {...scrolling} className={cx(classes.frame, scroll ? classes.scroll : undefined)}>
			{table}
		</div>
	);
}
