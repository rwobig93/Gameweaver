import { type ComponentPropsWithRef, type ReactNode, useId } from "react";
import classes from "./Choice.module.css";
import { cx } from "./cx";

export interface CheckboxProps extends Omit<ComponentPropsWithRef<"input">, "type" | "children" | "id"> {
	/** The accessible name of the box; keep explanations in `hint`. */
	label: ReactNode;
	hint?: ReactNode;
	error?: ReactNode;
	onCheckedChange?: (checked: boolean) => void;
}

export function Checkbox({ label, hint, error, onCheckedChange, onChange, className, ...rest }: CheckboxProps) {
	const id = useId();
	const describedBy = [hint ? `${id}-hint` : null, error ? `${id}-error` : null].filter(Boolean).join(" ") || undefined;
	return (
		<div className={cx(classes.choice, className)}>
			<label className={classes.control}>
				<input
					{...rest}
					type="checkbox"
					className={classes.input}
					aria-describedby={describedBy}
					aria-invalid={error ? true : undefined}
					onChange={(event) => {
						onChange?.(event);
						onCheckedChange?.(event.target.checked);
					}}
				/>
				<span>{label}</span>
			</label>
			{hint ? (
				<p id={`${id}-hint`} className={classes.hint}>
					{hint}
				</p>
			) : null}
			{error ? (
				<p id={`${id}-error`} className={classes.error}>
					{error}
				</p>
			) : null}
		</div>
	);
}
