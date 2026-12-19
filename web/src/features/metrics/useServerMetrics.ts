import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { queryKeys } from "@/lib/api/keys";
import { useTopic } from "@/lib/ws/useTopic";
import { type MetricsHistory, type MetricsRange, metricsApi } from "./api";
import { appendLive, historyPoints, type SeriesPoint, showsLive } from "./series";

export interface ServerMetrics {
	points: SeriesPoint[];
	networkAvailable: boolean;
	isPending: boolean;
	error: Error | null;
	refetch: () => void;
}

interface Live {
	/** Identifies the history the samples extend, so a new fetch starts clean. */
	base: unknown;
	points: SeriesPoint[] | null;
}

function selectHistory(history: MetricsHistory): { points: SeriesPoint[]; networkAvailable: boolean } {
	return { points: historyPoints(history), networkAvailable: history.network_available };
}

/** History of a server's resource use for a range, extended by live samples on `server:{id}` for short ranges. */
export function useServerMetrics(serverId: string, range: MetricsRange): ServerMetrics {
	const query = useQuery({
		queryKey: queryKeys.serverMetrics.history(serverId, range),
		queryFn: () => metricsApi.history(serverId, range),
		select: selectHistory,
	});
	const [live, setLive] = useState<Live>({ base: null, points: null });
	const base = query.data;

	useTopic(
		query.data && showsLive(range) ? `server:${serverId}` : null,
		(payload) => {
			if (payload.type === "server_metrics" && base) {
				setLive((prev) => ({ base, points: appendLive(prev.base === base && prev.points ? prev.points : base.points, payload, range) }));
			}
		},
		{ onResync: () => void query.refetch() },
	);

	const points = live.base === base && live.points ? live.points : (base?.points ?? []);
	const networkAvailable = (base?.networkAvailable ?? false) || points.some((point) => point.rx !== null || point.tx !== null);
	return { points, networkAvailable, isPending: query.isPending, error: query.error, refetch: () => void query.refetch() };
}
