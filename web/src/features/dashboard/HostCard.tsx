import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useState } from "react";
import { StatusBadge } from "@/components/status";
import { ProgressBar } from "@/components/ui";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import { useTopic } from "@/lib/ws/useTopic";
import { dashboardApi, type HostItem, type HostLoad } from "./api";
import classes from "./Dashboard.module.css";
import { formatDuration, formatGiB, percent } from "./format";
import { refreshDashboard } from "./refresh";

export interface HostCardProps {
	host: HostItem;
	/** Clock for the downtime text; tests pass a fixed one. */
	now?: () => number;
}

export function HostCard({ host, now = Date.now }: HostCardProps) {
	const client = useQueryClient();
	const online = host.status === "online";
	const initial = useQuery({
		queryKey: queryKeys.dashboard.hostDetail(host.id),
		queryFn: () => dashboardApi.hostLoad(host.id),
		enabled: online,
	});
	const [live, setLive] = useState<HostLoad | null>(null);
	useTopic(`host:${host.id}`, (payload) => {
		if (payload.type === "host_metrics") {
			setLive({ cpuPercent: payload.cpu_tenths / 10, memoryUsedBytes: payload.memory_used_bytes, memoryTotalBytes: payload.memory_total_bytes });
		} else if (payload.type === "host_presence") {
			setLive(null);
			void refreshDashboard(client);
		}
	});
	const load = live ?? initial.data ?? null;
	const lastSeen = host.last_seen_at ? Date.parse(host.last_seen_at) : Number.NaN;
	const memory = load ? percent(load.memoryUsedBytes, load.memoryTotalBytes) : 0;

	return (
		<li className={`${classes.cardWrap} ${online ? "" : "border-status-error"}`}>
			<div className={classes.card}>
				<div className={classes.cardBody}>
					<div className={classes.cardTitle}>
						<Link to="/hosts/$hostId" params={{ hostId: host.id }} className={classes.cardName}>
							{host.name}
						</Link>
						<StatusBadge state={host.status} />
					</div>
					<span className={classes.cardGame}>
						{host.os} {host.arch}
					</span>
					{online ? (
						load ? (
							<div className={classes.gauges}>
								<div className={classes.gauge}>
									<span>CPU {Math.round(load.cpuPercent)}%</span>
									<ProgressBar label={`CPU of ${host.name}`} value={load.cpuPercent} />
								</div>
								<div className={classes.gauge}>
									<span>
										Memory {formatGiB(load.memoryUsedBytes)} of {formatGiB(load.memoryTotalBytes)}
									</span>
									<ProgressBar label={`Memory of ${host.name}`} value={memory} />
								</div>
							</div>
						) : (
							<span className={classes.cardGame}>Waiting for the first sample</span>
						)
					) : (
						<p className={classes.offline} role="status">
							{Number.isNaN(lastSeen)
								? "Never connected"
								: `Went offline at ${formatDateTime(lastSeen)} (down for ${formatDuration(now() - lastSeen)})`}
						</p>
					)}
				</div>
			</div>
		</li>
	);
}
