import classes from "./Metrics.module.css";
import type { ChartSeries } from "./TimeSeriesChart";

export interface MetricSummaryProps {
	id?: string;
	series: readonly ChartSeries[];
	formatValue: (value: number) => string;
}

function present(values: ReadonlyArray<number | null>): number[] {
	return values.filter((value): value is number => value !== null);
}

/** Text summary of each series: latest value, average and maximum. */
export function MetricSummary({ id, series, formatValue }: MetricSummaryProps) {
	return (
		<ul id={id} className={classes.summary}>
			{series.map((item) => {
				const values = present(item.values);
				if (values.length === 0) {
					return <li key={item.name}>{item.name}: no data</li>;
				}
				const average = values.reduce((sum, value) => sum + value, 0) / values.length;
				return (
					<li key={item.name}>
						{item.name}: current {formatValue(values[values.length - 1] ?? 0)}, average {formatValue(average)}, maximum{" "}
						{formatValue(Math.max(...values))}
					</li>
				);
			})}
		</ul>
	);
}
