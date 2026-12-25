import { SimpleTable } from "@/components/data";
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
		<SimpleTable
			caption={caption}
			scroll
			rows={indexes}
			rowKey={(index) => String(times[index])}
			columns={[
				{ id: "time", header: "Time", primary: true, cell: (index) => formatTime(times[index] ?? 0) },
				...series.map((item) => ({
					id: item.name,
					header: item.name,
					cell: (index: number) => {
						const value = item.values[index];
						return value === null || value === undefined ? "-" : formatValue(value);
					},
				})),
			]}
		/>
	);
}
