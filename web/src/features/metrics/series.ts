import type { EventPayload } from "@/lib/protocol/gen/browser/EventPayload";
import { type MetricPoint, type MetricsHistory, type MetricsRange, RANGES } from "./api";

/** Most points kept per series, whatever the range. */
export const MAX_POINTS = 2000;

export interface SeriesPoint {
	at: number;
	cpu: number;
	memory: number;
	players: number | null;
	rx: number | null;
	tx: number | null;
}

export function toPoint(point: MetricPoint): SeriesPoint {
	return {
		at: Date.parse(point.at),
		cpu: point.cpu_percent,
		memory: point.memory_bytes,
		players: point.players ?? null,
		rx: point.net_rx_bytes_per_sec ?? null,
		tx: point.net_tx_bytes_per_sec ?? null,
	};
}

export function historyPoints(history: MetricsHistory): SeriesPoint[] {
	return history.points.map(toPoint).filter((point) => Number.isFinite(point.at));
}

type LiveSample = Extract<EventPayload, { type: "server_metrics" }>;

/** Live samples arrive every few seconds; only ranges at one-minute resolution show them. */
export function showsLive(range: MetricsRange): boolean {
	return range === "5m" || range === "1h";
}

/** Appends a live sample, drops points outside the range window and keeps the series bounded. */
export function appendLive(points: readonly SeriesPoint[], sample: LiveSample, range: MetricsRange): SeriesPoint[] {
	const at = Date.parse(sample.at);
	if (!Number.isFinite(at) || !showsLive(range)) {
		return points.slice();
	}
	const last = points[points.length - 1];
	if (last && at <= last.at) {
		return points.slice();
	}
	const window = RANGES.find((item) => item.value === range)?.ms ?? 0;
	const next: SeriesPoint = {
		at,
		cpu: sample.cpu_tenths / 10,
		memory: sample.memory_bytes,
		players: sample.players ?? null,
		rx: sample.net_rx_bytes_per_sec ?? null,
		tx: sample.net_tx_bytes_per_sec ?? null,
	};
	const kept = points.filter((point) => point.at >= at - window);
	kept.push(next);
	return kept.length > MAX_POINTS ? kept.slice(kept.length - MAX_POINTS) : kept;
}
