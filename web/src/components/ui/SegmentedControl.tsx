import type { ReactNode } from "react";
import classes from "./SegmentedControl.module.css";

export interface SegmentOption<T extends string> {
	value: T;
	label: ReactNode;
	/** Accessible name when the visible label is an abbreviation. */
	srLabel?: string;
	icon?: ReactNode;
	disabled?: boolean;
}

export interface SegmentedControlProps<T extends string> {
	/** Accessible name of the group. */
	label: string;
	options: readonly SegmentOption<T>[];
	value: T;
	onChange: (value: T) => void;
}

/** One choice out of a few, shown side by side; the chosen button is `aria-pressed`. */
export function SegmentedControl<T extends string>({ label, options, value, onChange }: SegmentedControlProps<T>) {
	return (
		<fieldset className={classes.group}>
			<legend className="gw-sr-only">{label}</legend>
			{options.map((option) => (
				<button
					key={option.value}
					type="button"
					className={classes.segment}
					aria-pressed={option.value === value}
					disabled={option.disabled}
					onClick={() => onChange(option.value)}
				>
					{option.icon ? (
						<span className={classes.icon} aria-hidden="true">
							{option.icon}
						</span>
					) : null}
					{option.srLabel ? (
						<>
							<span aria-hidden="true">{option.label}</span>
							<span className="gw-sr-only">{option.srLabel}</span>
						</>
					) : (
						option.label
					)}
				</button>
			))}
		</fieldset>
	);
}
