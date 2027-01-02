import type { ComponentPropsWithRef, ReactNode } from "react";
import { cx } from "../ui/cx";
import classes from "./RowList.module.css";

export interface RowListProps extends Omit<ComponentPropsWithRef<"ul">, "className"> {
	/** The rows happen in order, such as the steps of a run. */
	ordered?: boolean;
	/** Draws a border around the list, for one that is not the whole content of a surface. */
	framed?: boolean;
}

/** Rows of status, text and actions that share their columns, so the text starts at one position however wide a status is. */
export function RowList({ ordered = false, framed = false, ref: _, ...rest }: RowListProps) {
	const List = ordered ? "ol" : "ul";
	return (
		<div className={classes.container}>
			<List {...rest} className={cx(classes.list, framed ? classes.framed : undefined)} />
		</div>
	);
}

export interface RowListItemProps extends Omit<ComponentPropsWithRef<"li">, "className"> {
	/** A `StatusBadge` or `Badge`. */
	status: ReactNode;
	actions?: ReactNode;
}

export function RowListItem({ status, actions, children, ...rest }: RowListItemProps) {
	return (
		<li {...rest} className={classes.item}>
			<div className={classes.status}>{status}</div>
			<div className={classes.text}>{children}</div>
			{actions ? <div className={classes.actions}>{actions}</div> : null}
		</li>
	);
}
