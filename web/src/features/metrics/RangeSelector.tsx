import { Button } from "@/components/ui";
import { type MetricsRange, RANGES } from "./api";
import classes from "./Metrics.module.css";

export interface RangeSelectorProps {
	value: MetricsRange;
	onChange: (range: MetricsRange) => void;
}

/** Segmented choice of the time span a chart covers. */
export function RangeSelector({ value, onChange }: RangeSelectorProps) {
	return (
		<fieldset className={classes.ranges}>
			<legend className={classes.legendHidden}>Time range</legend>
			{RANGES.map((range) => (
				<Button
					key={range.value}
					variant={range.value === value ? "filled" : "outlined"}
					aria-pressed={range.value === value}
					onClick={() => onChange(range.value)}
				>
					<span aria-hidden="true">{range.value}</span>
					<span className="gw-sr-only">{range.label}</span>
				</Button>
			))}
		</fieldset>
	);
}
