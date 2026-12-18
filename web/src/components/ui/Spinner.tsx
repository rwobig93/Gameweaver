import { cx } from "./cx";
import classes from "./Spinner.module.css";

export interface SpinnerProps {
	/** Accessible name; without it the spinner is decorative and hidden from assistive technology. */
	label?: string;
	className?: string;
}

export function Spinner({ label, className }: SpinnerProps) {
	if (label) {
		return <span className={cx(classes.spinner, className)} role="status" aria-label={label} />;
	}
	return <span className={cx(classes.spinner, className)} aria-hidden="true" />;
}
