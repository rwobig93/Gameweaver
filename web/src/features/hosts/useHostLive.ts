import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { queryKeys } from "@/lib/api/keys";
import { useTopic } from "@/lib/ws/useTopic";
import { type HostDetail, hostsApi } from "./api";

/** The newest resource values of an online host. */
export interface HostLive {
	cpuPercent: number;
	memoryUsedBytes: number;
	memoryTotalBytes: number;
	rxBytesPerSec: number;
	txBytesPerSec: number;
	at: string;
}

export function liveFromDetail(detail: HostDetail): HostLive | null {
	const metrics = detail.metrics;
	return metrics
		? {
				cpuPercent: metrics.cpu_percent,
				memoryUsedBytes: metrics.memory_used_bytes,
				memoryTotalBytes: metrics.memory_total_bytes,
				rxBytesPerSec: metrics.net_rx_bytes_per_sec,
				txBytesPerSec: metrics.net_tx_bytes_per_sec,
				at: metrics.at,
			}
		: null;
}

/** Live values of a host: the detail's latest sample, replaced by each sample pushed on `host:{id}` while online. */
export function useHostLive(hostId: string, online: boolean): HostLive | null {
	const client = useQueryClient();
	const initial = useQuery({
		queryKey: queryKeys.hosts.detail(hostId),
		queryFn: () => hostsApi.get(hostId),
		enabled: online,
	});
	const [pushed, setPushed] = useState<HostLive | null>(null);
	useTopic(
		online ? `host:${hostId}` : null,
		(payload) => {
			if (payload.type === "host_metrics") {
				setPushed({
					cpuPercent: payload.cpu_tenths / 10,
					memoryUsedBytes: payload.memory_used_bytes,
					memoryTotalBytes: payload.memory_total_bytes,
					rxBytesPerSec: payload.net_rx_bytes_per_sec,
					txBytesPerSec: payload.net_tx_bytes_per_sec,
					at: payload.at,
				});
			} else if (payload.type === "host_presence") {
				setPushed(null);
				void client.invalidateQueries({ queryKey: queryKeys.hosts.all() });
			}
		},
		{ onResync: () => void initial.refetch() },
	);
	if (!online) {
		return null;
	}
	return pushed ?? (initial.data ? liveFromDetail(initial.data) : null);
}
