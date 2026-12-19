import { useState } from "react";
import { ErrorState, Skeleton } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
import type { MetricsRange } from "./api";
import { RANGES } from "./api";
import { formatBytes, formatCount, formatPercent, formatRate, formatTime } from "./format";
import { MetricChart } from "./MetricChart";
import classes from "./Metrics.module.css";
import { RangeSelector } from "./RangeSelector";
import { useServerMetrics } from "./useServerMetrics";

export interface MetricsPanelProps {
	serverId: string;
	initialRange?: MetricsRange;
}

/** CPU, memory, players and (where the host accounts it) network charts of one server with a range selector. */
export function MetricsPanel({ serverId, initialRange = "1h" }: MetricsPanelProps) {
	const [range, setRange] = useState<MetricsRange>(initialRange);
	const metrics = useServerMetrics(serverId, range);
	const withDate = (RANGES.find((item) => item.value === range)?.ms ?? 0) > 24 * 60 * 60_000;
	const time = (ms: number): string => formatTime(ms, withDate);
	const { points } = metrics;
	const times = points.map((point) => point.at);
	const hasPlayers = points.some((point) => point.players !== null);

	return (
		<section className={classes.panel} aria-label="Resource use">
			<RangeSelector value={range} onChange={setRange} />
			{metrics.error ? (
				<ErrorState
					message={metrics.error.message}
					{...(metrics.error instanceof ApiError ? { requestId: metrics.error.requestId } : {})}
					onRetry={metrics.refetch}
				/>
			) : metrics.isPending ? (
				<Skeleton shape="block" />
			) : (
				<div className={classes.grid2}>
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
					{hasPlayers ? (
						<MetricChart
							title="Players"
							times={times}
							series={[{ name: "Players", values: points.map((point) => point.players) }]}
							formatValue={formatCount}
							formatTime={time}
						/>
					) : null}
					{metrics.networkAvailable ? (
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
					) : null}
				</div>
			)}
		</section>
	);
}
