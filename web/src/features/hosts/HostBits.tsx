import { Link } from "@tanstack/react-router";
import { Badge } from "@/components/ui";
import { formatGiB, percent } from "@/features/dashboard/format";
import { formatRate } from "@/features/metrics/format";
import type { HostSummary } from "./api";
import { type HostLive, useHostLive } from "./useHostLive";

export function HostLink({ host }: { host: Pick<HostSummary, "id" | "name"> }) {
	return (
		<Link to="/hosts/$hostId" params={{ hostId: host.id }}>
			{host.name}
		</Link>
	);
}

/** "Update available" badge with the target version when the host is behind. */
export function UpdateBadge({ host }: { host: Pick<HostSummary, "update_available" | "update"> }) {
	if (!host.update_available) {
		return null;
	}
	return <Badge tone="warning">{host.update.version ? `Update to ${host.update.version}` : "Update available"}</Badge>;
}

export function memoryPercent(live: HostLive): number {
	return percent(live.memoryUsedBytes, live.memoryTotalBytes);
}

export function memoryText(live: HostLive): string {
	return `${formatGiB(live.memoryUsedBytes)} of ${formatGiB(live.memoryTotalBytes)}`;
}

export function rateText(live: HostLive): string {
	return `in ${formatRate(live.rxBytesPerSec)}, out ${formatRate(live.txBytesPerSec)}`;
}

/** CPU and memory now, for a table cell. */
export function HostLoadCell({ host }: { host: Pick<HostSummary, "id" | "status"> }) {
	const live = useHostLive(host.id, host.status === "online");
	if (host.status !== "online") {
		return <span>-</span>;
	}
	return live ? (
		<span>
			CPU {Math.round(live.cpuPercent)}%, RAM {Math.round(memoryPercent(live))}%
		</span>
	) : (
		<span>Waiting for a sample</span>
	);
}
