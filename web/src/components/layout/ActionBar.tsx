import type { ReactNode } from "react";
import { cx } from "@/components/ui/cx";
import classes from "./ActionBar.module.css";

export interface ActionBarProps {
	/** Keeps the bar at the bottom of the window while the form above scrolls. */
	sticky?: boolean;
	/** Announced state at the end of the bar, for example "Unsaved changes". */
	status?: ReactNode;
	/** The buttons, the primary one first. */
	children: ReactNode;
}

/** The save and discard row of a form. */
export function ActionBar({ sticky = false, status, children }: ActionBarProps) {
	return (
		<div className={cx(classes.bar, sticky ? classes.sticky : undefined)}>
			{children}
			{status === undefined ? null : (
				<span role="status" className={classes.status}>
					{status}
				</span>
			)}
		</div>
	);
}
