import { useId, useState } from "react";
import { Card, Switch } from "@/components/ui";
import { MetricSummary } from "./MetricSummary";
import classes from "./Metrics.module.css";
import { MetricTable } from "./MetricTable";
import { type ChartSeries, TimeSeriesChart } from "./TimeSeriesChart";

export interface MetricChartProps {
	title: string;
	times: readonly number[];
	series: readonly ChartSeries[];
	formatValue: (value: number) => string;
	formatTime: (ms: number) => string;
}

/** One metric: chart, text summary and a switch to the data table. */
export function MetricChart({ title, times, series, formatValue, formatTime }: MetricChartProps) {
	const summaryId = useId();
	const [table, setTable] = useState(false);
	return (
		<Card className={classes.metric}>
			<div className={classes.metricHead}>
				<h3 className={classes.metricTitle}>{title}</h3>
				<Switch label="Show as table" checked={table} onCheckedChange={setTable} />
			</div>
			{times.length === 0 ? (
				<p className={classes.empty}>No data for this range yet</p>
			) : table ? (
				<MetricTable caption={title} times={times} series={series} formatValue={formatValue} formatTime={formatTime} />
			) : (
				<TimeSeriesChart label={title} times={times} series={series} formatValue={formatValue} formatTime={formatTime} describedBy={summaryId} />
			)}
			<MetricSummary id={summaryId} series={series} formatValue={formatValue} />
			{series.length > 1 && !table && times.length > 0 ? (
				<ul className={classes.legend} aria-hidden="true">
					{series.map((item, index) => (
						<li key={item.name} className={classes[`swatch${index % 3}`]}>
							{item.name}
						</li>
					))}
				</ul>
			) : null}
		</Card>
	);
}
