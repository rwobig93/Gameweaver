import type { ReactNode } from "react";
import classes from "./KeyValueList.module.css";

export interface KeyValueItem {
	label: string;
	value: ReactNode;
}

export interface KeyValueListProps {
	items: readonly KeyValueItem[];
	/** Accessible name, when no heading above names the facts. */
	label?: string;
}

/** Facts as label and value pairs, side by side where there is room and stacked where there is not. */
export function KeyValueList({ items, label }: KeyValueListProps) {
	return (
		<div className={classes.container}>
			<dl className={classes.list} aria-label={label}>
				{items.map((item) => (
					<div key={item.label} className={classes.item}>
						<dt className={classes.label}>{item.label}</dt>
						<dd className={classes.value}>{item.value}</dd>
					</div>
				))}
			</dl>
		</div>
	);
}
