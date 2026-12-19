import classes from "./Metrics.module.css";
import type { ChartSeries } from "./TimeSeriesChart";

/** Rows shown, newest first. */
export const TABLE_ROWS = 200;

export interface MetricTableProps {
	caption: string;
	times: readonly number[];
	series: readonly ChartSeries[];
	formatValue: (value: number) => string;
	formatTime: (ms: number) => string;
}

/** The same data as the chart, as a table for assistive technology and exact reading. */
export function MetricTable({ caption, times, series, formatValue, formatTime }: MetricTableProps) {
	const indexes = times
		.map((_, index) => index)
		.reverse()
		.slice(0, TABLE_ROWS);
	return (
		<section
			className={classes.tableWrap}
			aria-label={`${caption} table`}
			// biome-ignore lint/a11y/noNoninteractiveTabindex: a scrollable table must be focusable so the keyboard can scroll it
			tabIndex={0} // eslint-disable-line jsx-a11y/no-noninteractive-tabindex
		>
			<table className={classes.table}>
				<caption>{caption}</caption>
				<thead>
					<tr>
						<th scope="col">Time</th>
						{series.map((item) => (
							<th key={item.name} scope="col">
								{item.name}
							</th>
						))}
					</tr>
				</thead>
				<tbody>
					{indexes.map((index) => (
						<tr key={times[index]}>
							<th scope="row">{formatTime(times[index] ?? 0)}</th>
							{series.map((item) => {
								const value = item.values[index];
								return <td key={item.name}>{value === null || value === undefined ? "-" : formatValue(value)}</td>;
							})}
						</tr>
					))}
				</tbody>
			</table>
		</section>
	);
}
