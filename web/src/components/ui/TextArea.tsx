import type { ComponentPropsWithRef, ReactNode } from "react";
import { cx } from "./cx";
import { Field } from "./Field";
import classes from "./TextArea.module.css";

export interface TextAreaProps extends Omit<ComponentPropsWithRef<"textarea">, "id"> {
	label: string;
	hideLabel?: boolean;
	hint?: ReactNode;
	error?: ReactNode;
	/** Monospace text for code, keys and argument lists. */
	mono?: boolean;
}

export function TextArea({ label, hideLabel, hint, error, mono = false, rows = 4, className, ...rest }: TextAreaProps) {
	return (
		<Field label={label} hideLabel={hideLabel} hint={hint} error={error}>
			{(control) => <textarea {...rest} {...control} rows={rows} className={cx(classes.area, mono ? classes.mono : undefined, className)} />}
		</Field>
	);
}
