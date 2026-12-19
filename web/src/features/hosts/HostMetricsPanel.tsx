import { useState } from "react";
import { ErrorState, Skeleton } from "@/components/ui";
import { type MetricsRange, RANGES } from "@/features/metrics/api";
import { formatBytes, formatPercent, formatRate, formatTime } from "@/features/metrics/format";
import { MetricChart } from "@/features/metrics/MetricChart";
import metricClasses from "@/features/metrics/Metrics.module.css";
import { RangeSelector } from "@/features/metrics/RangeSelector";
import { describeError } from "@/lib/api/describeError";
import { useHostMetrics } from "./useHostMetrics";

export interface HostMetricsPanelProps {
	hostId: string;
	online: boolean;
}

/** CPU, memory and network charts of one host with a range selector. */
export function HostMetricsPanel({ hostId, online }: HostMetricsPanelProps) {
	const [range, setRange] = useState<MetricsRange>("1h");
	const metrics = useHostMetrics(hostId, range, online);
	const withDate = (RANGES.find((item) => item.value === range)?.ms ?? 0) > 24 * 60 * 60_000;
	const time = (ms: number): string => formatTime(ms, withDate);
	const { points } = metrics;
	const times = points.map((point) => point.at);
	const error = metrics.error ? describeError(metrics.error) : null;

	return (
		<section className={metricClasses.panel} aria-label="Resource use">
			<h2 className="gw-sr-only">Resource use</h2>
			<RangeSelector value={range} onChange={setRange} />
			{error ? (
				<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={metrics.refetch} />
			) : metrics.isPending ? (
				<Skeleton shape="block" />
			) : (
				<div className={metricClasses.grid2}>
					<MetricChart
						title="CPU use"
						times={times}
						series={[{ name: "CPU", values: points.map((point) => point.cpu) }]}
						formatValue={formatPercent}
						formatTime={time}
					/>
					<MetricChart
						title="Memory"
						times={times}
						series={[{ name: "Memory", values: points.map((point) => point.memory) }]}
						formatValue={formatBytes}
						formatTime={time}
					/>
					<MetricChart
						title="Network"
						times={times}
						series={[
							{ name: "Receive", values: points.map((point) => point.rx) },
							{ name: "Send", values: points.map((point) => point.tx) },
						]}
						formatValue={formatRate}
						formatTime={time}
					/>
				</div>
			)}
		</section>
	);
}
