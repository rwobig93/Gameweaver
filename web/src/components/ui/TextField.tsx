import type { ComponentPropsWithRef, ReactNode } from "react";
import { cx } from "./cx";
import { Field } from "./Field";
import classes from "./TextField.module.css";

export interface TextFieldProps extends Omit<ComponentPropsWithRef<"input">, "id"> {
	label: string;
	hideLabel?: boolean;
	hint?: ReactNode;
	error?: ReactNode;
	/** Control placed inside the right edge of the input, for example a visibility toggle. */
	adornment?: ReactNode;
}

export function TextField({ label, hideLabel, hint, error, adornment, className, ...rest }: TextFieldProps) {
	return (
		<Field label={label} hideLabel={hideLabel} hint={hint} error={error}>
			{(control) => (
				<span className={classes.wrap}>
					<input {...rest} {...control} className={cx(classes.input, adornment ? classes.padded : undefined, className)} />
					{adornment ? <span className={classes.adornment}>{adornment}</span> : null}
				</span>
			)}
		</Field>
	);
}
