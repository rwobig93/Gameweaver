import type { ComponentPropsWithRef, ReactNode } from "react";
import { cx } from "./cx";
import { Field } from "./Field";
import classes from "./FileInput.module.css";

export interface FileInputProps extends Omit<ComponentPropsWithRef<"input">, "id" | "type" | "value"> {
	label: string;
	hideLabel?: boolean;
	hint?: ReactNode;
	error?: ReactNode;
}

export function FileInput({ label, hideLabel, hint, error, className, ...rest }: FileInputProps) {
	return (
		<Field label={label} hideLabel={hideLabel} hint={hint} error={error}>
			{(control) => <input {...rest} {...control} type="file" className={cx(classes.file, className)} />}
		</Field>
	);
}
