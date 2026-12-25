import { type ComponentPropsWithRef, type ReactNode, useId } from "react";
import classes from "./Choice.module.css";
import { cx } from "./cx";

export interface RadioOption {
	value: string;
	/** The accessible name of the option. */
	label: ReactNode;
	/** Explanation or the reason it is off. */
	hint?: ReactNode;
	/** Badges beside the label. */
	meta?: ReactNode;
	disabled?: boolean;
}

export interface RadioGroupProps extends Omit<ComponentPropsWithRef<"div">, "onChange"> {
	/** Accessible name of the group. */
	label: string;
	hideLabel?: boolean;
	options: readonly RadioOption[];
	value: string;
	onChange: (value: string) => void;
	/** `cards` puts every option in its own framed block. */
	variant?: "list" | "cards";
	hint?: ReactNode;
	error?: ReactNode;
}

export function RadioGroup({ label, hideLabel, options, value, onChange, variant = "list", hint, error, className, ...rest }: RadioGroupProps) {
	const id = useId();
	const describedBy = [hint ? `${id}-hint` : null, error ? `${id}-error` : null].filter(Boolean).join(" ") || undefined;
	return (
		<div
			tabIndex={-1}
			{...rest}
			role="radiogroup"
			aria-labelledby={`${id}-label`}
			aria-describedby={describedBy}
			aria-invalid={error ? true : undefined}
			className={cx(classes.group, className)}
		>
			<span id={`${id}-label`} className={cx(classes.legend, hideLabel ? "gw-sr-only" : undefined)}>
				{label}
			</span>
			{hint ? (
				<p id={`${id}-hint`} className={classes.groupHint}>
					{hint}
				</p>
			) : null}
			<div className={variant === "cards" ? classes.cards : classes.list}>
				{options.map((option) => {
					const hintId = `${id}-${option.value}-hint`;
					const metaId = `${id}-${option.value}-meta`;
					const described = [option.meta ? metaId : null, option.hint ? hintId : null].filter(Boolean).join(" ") || undefined;
					return (
						<div key={option.value} className={cx(classes.choice, variant === "cards" ? classes.card : undefined)}>
							<label className={classes.control}>
								<input
									type="radio"
									className={classes.input}
									name={id}
									value={option.value}
									checked={value === option.value}
									disabled={option.disabled}
									aria-describedby={described}
									onChange={() => onChange(option.value)}
								/>
								<span className={classes.label}>{option.label}</span>
							</label>
							{option.meta ? (
								<div id={metaId} className={classes.meta}>
									{option.meta}
								</div>
							) : null}
							{option.hint ? (
								<p id={hintId} className={classes.hint}>
									{option.hint}
								</p>
							) : null}
						</div>
					);
				})}
			</div>
			{error ? (
				<p id={`${id}-error`} className={classes.groupError}>
					{error}
				</p>
			) : null}
		</div>
	);
}
