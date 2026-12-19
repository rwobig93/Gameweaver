import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { type MetricsRange, RANGES } from "@/features/metrics/api";
import { showsLive } from "@/features/metrics/series";
import { queryKeys } from "@/lib/api/keys";
import { useTopic } from "@/lib/ws/useTopic";
import { type HostMetricsHistory, hostsApi } from "./api";

export interface HostPoint {
	at: number;
	cpu: number;
	memory: number;
	rx: number;
	tx: number;
}

/** Most points kept per series. */
export const MAX_POINTS = 2000;

export function historyPoints(history: HostMetricsHistory): HostPoint[] {
	return history.points
		.map((point) => ({
			at: Date.parse(point.at),
			cpu: point.cpu_percent,
			memory: point.memory_used_bytes,
			rx: point.net_rx_bytes_per_sec,
			tx: point.net_tx_bytes_per_sec,
		}))
		.filter((point) => Number.isFinite(point.at));
}

/** Appends a live sample, drops points outside the range window and keeps the series bounded. */
export function appendSample(points: readonly HostPoint[], sample: HostPoint, range: MetricsRange): HostPoint[] {
	const last = points[points.length - 1];
	if (!showsLive(range) || !Number.isFinite(sample.at) || (last && sample.at <= last.at)) {
		return points.slice();
	}
	const window = RANGES.find((item) => item.value === range)?.ms ?? 0;
	const kept = points.filter((point) => point.at >= sample.at - window);
	kept.push(sample);
	return kept.length > MAX_POINTS ? kept.slice(kept.length - MAX_POINTS) : kept;
}

export interface HostMetrics {
	points: HostPoint[];
	isPending: boolean;
	error: Error | null;
	refetch: () => void;
}

interface Live {
	/** Identifies the history the samples extend, so a new fetch starts clean. */
	base: unknown;
	points: HostPoint[] | null;
}

/** History of a host's resource use for a range, extended by live samples on `host:{id}` for short ranges. */
export function useHostMetrics(hostId: string, range: MetricsRange, online: boolean): HostMetrics {
	const query = useQuery({
		queryKey: queryKeys.hosts.history(hostId, range),
		queryFn: () => hostsApi.history(hostId, range),
		select: historyPoints,
	});
	const [live, setLive] = useState<Live>({ base: null, points: null });
	const base = query.data;

	useTopic(
		online && base && showsLive(range) ? `host:${hostId}` : null,
		(payload) => {
			if (payload.type === "host_metrics" && base) {
				const sample: HostPoint = {
					at: Date.parse(payload.at),
					cpu: payload.cpu_tenths / 10,
					memory: payload.memory_used_bytes,
					rx: payload.net_rx_bytes_per_sec,
					tx: payload.net_tx_bytes_per_sec,
				};
				setLive((prev) => ({ base, points: appendSample(prev.base === base && prev.points ? prev.points : base, sample, range) }));
			}
		},
		{ onResync: () => void query.refetch() },
	);

	const points = live.base === base && live.points ? live.points : (base ?? []);
	return { points, isPending: query.isPending, error: query.error, refetch: () => void query.refetch() };
}
