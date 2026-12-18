import classes from "./ProgressBar.module.css";

export interface ProgressBarProps {
	/** Accessible name. */
	label: string;
	/** Current value; omit for an indeterminate bar. */
	value?: number;
	max?: number;
}

export function ProgressBar({ label, value, max = 100 }: ProgressBarProps) {
	return <progress className={classes.bar} aria-label={label} value={value} max={max} />;
}
