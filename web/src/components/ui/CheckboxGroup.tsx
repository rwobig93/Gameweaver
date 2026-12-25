import { type ComponentPropsWithRef, type ReactNode, useId } from "react";
import { Checkbox } from "./Checkbox";
import classes from "./Choice.module.css";
import { cx } from "./cx";

export interface CheckboxOption {
	value: string;
	label: ReactNode;
	hint?: ReactNode;
	disabled?: boolean;
}

export interface CheckboxGroupProps extends Omit<ComponentPropsWithRef<"fieldset">, "onChange"> {
	/** Legend of the group. */
	label: string;
	hideLabel?: boolean;
	hint?: ReactNode;
	error?: ReactNode;
	/** Lays the boxes out in as many columns as fit. */
	columns?: boolean;
	/** The boxes of the group; leave out to pass `Checkbox` elements or nested groups as children. */
	options?: readonly CheckboxOption[];
	value?: readonly string[];
	onChange?: (value: string[]) => void;
}

export function CheckboxGroup({ label, hideLabel, hint, error, columns, options, value = [], onChange, children, className, ...rest }: CheckboxGroupProps) {
	const id = useId();
	const describedBy = [hint ? `${id}-hint` : null, error ? `${id}-error` : null].filter(Boolean).join(" ") || undefined;
	return (
		<fieldset {...rest} aria-describedby={describedBy} className={cx(classes.group, className)}>
			<legend className={cx(classes.legend, hideLabel ? "gw-sr-only" : undefined)}>{label}</legend>
			{hint ? (
				<p id={`${id}-hint`} className={classes.groupHint}>
					{hint}
				</p>
			) : null}
			<div className={columns ? classes.columns : classes.list}>
				{options
					? options.map((option) => (
							<Checkbox
								key={option.value}
								label={option.label}
								hint={option.hint}
								disabled={option.disabled}
								checked={value.includes(option.value)}
								onCheckedChange={(on) => onChange?.(on ? [...value, option.value] : value.filter((entry) => entry !== option.value))}
							/>
						))
					: children}
			</div>
			{error ? (
				<p id={`${id}-error`} className={classes.groupError}>
					{error}
				</p>
			) : null}
		</fieldset>
	);
}
