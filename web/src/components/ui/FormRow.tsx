import type { ComponentPropsWithRef, ReactNode } from "react";
import { cx } from "./cx";
import classes from "./FormRow.module.css";

export interface FormRowProps extends ComponentPropsWithRef<"div"> {
	/** Buttons that belong to the row; they line up with the inputs, not with the labels. */
	actions?: ReactNode;
}

/** Fields side by side, wrapping onto their own lines when there is no room. */
export function FormRow({ actions, className, children, ...rest }: FormRowProps) {
	return (
		<div {...rest} className={cx(classes.row, className)}>
			{children}
			{actions ? <div className={classes.actions}>{actions}</div> : null}
		</div>
	);
}
