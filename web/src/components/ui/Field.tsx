import { type ReactNode, useId } from "react";
import { cx } from "./cx";
import classes from "./Field.module.css";

export interface FieldControlProps {
	id: string;
	"aria-describedby": string | undefined;
	"aria-invalid": true | undefined;
}

export interface FieldProps {
	label: string;
	/** Keeps the label for assistive technology only, where the surroundings already name the control. */
	hideLabel?: boolean | undefined;
	hint?: ReactNode;
	error?: ReactNode;
	/** Receives the ids and aria attributes that tie the control to its label, hint and error. */
	children: (control: FieldControlProps) => ReactNode;
}

export function Field({ label, hideLabel = false, hint, error, children }: FieldProps) {
	const id = useId();
	const hintId = `${id}-hint`;
	const errorId = `${id}-error`;
	const describedBy = [hint ? hintId : null, error ? errorId : null].filter(Boolean).join(" ") || undefined;

	return (
		<div className={classes.field}>
			<label htmlFor={id} className={cx(classes.label, hideLabel ? "gw-sr-only" : undefined)}>
				{label}
			</label>
			{children({ id, "aria-describedby": describedBy, "aria-invalid": error ? true : undefined })}
			{hint ? (
				<p id={hintId} className={classes.hint}>
					{hint}
				</p>
			) : null}
			{error ? (
				<p id={errorId} className={classes.error}>
					{error}
				</p>
			) : null}
		</div>
	);
}
