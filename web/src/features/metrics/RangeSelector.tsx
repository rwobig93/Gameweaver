import { SegmentedControl } from "@/components/ui";
import { type MetricsRange, RANGES } from "./api";

export interface RangeSelectorProps {
	value: MetricsRange;
	onChange: (range: MetricsRange) => void;
}

/** Segmented choice of the time span a chart covers. */
export function RangeSelector({ value, onChange }: RangeSelectorProps) {
	return (
		// A column layout would otherwise stretch the control across the page
		<div>
			<SegmentedControl
				label="Time range"
				options={RANGES.map((range) => ({ value: range.value, label: range.value, srLabel: range.label }))}
				value={value}
				onChange={onChange}
			/>
		</div>
	);
}
